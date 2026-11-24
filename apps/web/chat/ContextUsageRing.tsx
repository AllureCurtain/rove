"use client";

import { useEffect, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import { formatAttachmentBytes } from "./composer-files";
import { contextSegments } from "./context-segments";
import type { ContextUsage } from "./context-usage";

const CONTEXT_USAGE_MODE_KEY = "rove.ui-context-usage-mode";

/**
 * A hash is only ever compared for equality — the popover shows the same
 * 8…4 elision the token detail popover and the authorization panel give call
 * ids, rather than a third shortening rule to drift apart.
 */
function shortHash(value: string): string {
  return value.length <= 12 ? value : `${value.slice(0, 8)}…${value.slice(-4)}`;
}

/** Segment byte counts read the same way the attachment and pruning rows do. */
const formatSegmentBytes = formatAttachmentBytes;

/**
 * U6: the composer's context-occupancy affordance.
 *
 * The ring summarizes how much of the model's reported window the last turn
 * used; the popover it opens decomposes the prompt into the byte regions the
 * runtime measured (system & instructions / conversation / this turn) plus the
 * unfilled reserve, with a per-category drill-in carrying the build's own
 * identity. A provider that reports no window degrades to the bare count and a
 * bar of the prompt's own regions — never a reserve the model did not publish.
 */
export function ContextUsageRing({ usage, onOpenContextTools }: { usage: ContextUsage; onOpenContextTools?: () => void }) {
  const { t } = useCopy();
  const [mode, setMode] = useState<"used" | "remaining">(() =>
    typeof window !== "undefined" &&
    window.localStorage.getItem(CONTEXT_USAGE_MODE_KEY) === "remaining"
      ? "remaining"
      : "used",
  );
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLSpanElement>(null);

  // The popover closes on an outside pointer or Escape, like the other
  // disclosure surfaces (issue #32); the trigger stays reachable underneath.
  useEffect(() => {
    if (!open) {
      return;
    }
    function outside(event: PointerEvent) {
      if (event.target instanceof Node && !rootRef.current?.contains(event.target)) {
        setOpen(false);
      }
    }
    function escape(event: globalThis.KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
      }
    }
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  function toggleMode() {
    setMode((current) => {
      const next = current === "used" ? "remaining" : "used";
      window.localStorage.setItem(CONTEXT_USAGE_MODE_KEY, next);
      return next;
    });
  }

  const number = new Intl.NumberFormat("en-US");
  const used = number.format(usage.used);
  const ariaLabel =
    usage.window === null
      ? t("chat.usageAriaNoWindow", { used })
      : t("chat.usageAriaUsed", {
          used,
          total: number.format(usage.window),
        });
  const display =
    mode === "remaining" && usage.window !== null
      ? t("chat.usageModeRemaining", {
          n: number.format(Math.max(0, usage.window - usage.used)),
        })
      : t("chat.usageModeUsed", { n: used });
  const cacheTitle =
    usage.cacheRatio !== null
      ? ` ${t("chat.usageCache", { percent: Math.round(usage.cacheRatio * 100) })}`
      : "";
  const percent =
    usage.ratio === null ? null : Math.round(usage.ratio * 100);
  // U6: the build's measured byte regions become the composition bar. A turn
  // that recorded no prompt identity — or an older record the decoder held
  // back — renders no bar rather than a split the runtime never made.
  const segments = contextSegments(usage.promptBuild);
  const build = usage.promptBuild;

  return (
    <span className="context-usage-root" ref={rootRef}>
      <button
        type="button"
        className="context-usage"
        data-tone={usage.tone}
        data-window={usage.window !== null ? "known" : "unknown"}
        onClick={() => setOpen((value) => !value)}
        aria-label={ariaLabel}
        aria-expanded={open}
        aria-haspopup="true"
        title={`${ariaLabel}.${cacheTitle}`}
      >
        {usage.window !== null ? (
          <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
            <circle className="context-usage__track" cx="8" cy="8" r="6.5" fill="none" strokeWidth="2.5" />
            <circle
              className="context-usage__fill"
              cx="8"
              cy="8"
              r="6.5"
              fill="none"
              strokeWidth="2.5"
              strokeDasharray={`${Math.min(1, usage.ratio ?? 0) * 40.84} 40.84`}
              transform="rotate(-90 8 8)"
            />
          </svg>
        ) : null}
        <span className="context-usage__value">{display}</span>
      </button>
      {open ? (
        <div className="context-usage__popover" role="dialog" aria-label={ariaLabel}>
          {/* The bar partitions the whole the model reported. With a known
              window each segment fills `share × ratio` of the track and the
              leftover is the reserve; without a window there is no whole to
              reserve against, so the prompt's own regions are drawn at their
              measured shares — never stretched to fill a total that was not
              reported. */}
          {segments !== null ? (
            <div
              className="context-usage__bar"
              role="img"
              aria-label={t("chat.usageCompositionAria")}
            >
              {segments.segments.map((segment) => (
                <span
                  key={segment.kind}
                  className="context-usage__segment"
                  data-segment={segment.kind}
                  style={{
                    flexGrow:
                      usage.window !== null
                        ? Math.max(0, segment.share * (usage.ratio ?? 0))
                        : Math.max(0, segment.share),
                  }}
                />
              ))}
              {usage.window !== null && usage.ratio !== null && usage.ratio < 1 ? (
                <span
                  className="context-usage__segment context-usage__segment--reserve"
                  data-segment="reserve"
                  style={{ flexGrow: 1 - usage.ratio }}
                />
              ) : null}
            </div>
          ) : null}
          <dl className="context-usage__facts">
            <div>
              <dt>{t("chat.usageInput")}</dt>
              <dd>{number.format(usage.prompt)}</dd>
            </div>
            <div>
              <dt>{t("chat.usageOutput")}</dt>
              <dd>{number.format(usage.completion)}</dd>
            </div>
            <div>
              <dt>{t("chat.usageCachedRow")}</dt>
              <dd>
                {usage.cached > 0
                  ? `${number.format(usage.cached)}${
                      usage.cacheRatio !== null
                        ? ` (${Math.round(usage.cacheRatio * 100)}%)`
                        : ""
                    }`
                  : "0"}
              </dd>
            </div>
            {usage.window !== null ? (
              <div>
                <dt>{t("chat.usageWindow")}</dt>
                <dd>
                  {percent !== null
                    ? t("chat.usageWindowFill", {
                        used,
                        total: number.format(usage.window),
                        percent,
                      })
                    : number.format(usage.window)}
                </dd>
              </div>
            ) : null}
          </dl>
          {/* Per-category drill-in: the segment rows read the same measured
              bytes the bar draws, and the build facts underneath are the turn's
              own identity — the same reads TokenDetailPopover makes, folded
              here so the ring answers "what is the context made of" without a
              second disclosure surface. */}
          {segments !== null ? (
            <details className="context-usage__segments">
              <summary>{t("chat.usageComposition")}</summary>
              <dl className="context-usage__facts">
                {segments.segments.map((segment) => (
                  <div key={segment.kind}>
                    <dt>
                      <span
                        className="context-usage__swatch"
                        data-segment={segment.kind}
                        aria-hidden="true"
                      />
                      {t(`chat.usageSegment.${segment.kind}`)}
                    </dt>
                    <dd>
                      {t("chat.usageSegmentValue", {
                        bytes: formatSegmentBytes(segment.bytes),
                        percent: Math.round(segment.share * 100),
                      })}
                    </dd>
                  </div>
                ))}
              </dl>
              {build !== null ? (
                <dl className="context-usage__facts context-usage__facts--build">
                  <div>
                    <dt>{t("chat.tokenDetail.history")}</dt>
                    <dd>
                      {t("inspector.historyIncluded", {
                        included: number.format(build.included_history_messages),
                        dropped: number.format(build.dropped_history_messages),
                      })}
                    </dd>
                  </div>
                  <div>
                    <dt>{t("inspector.contextEstimate")}</dt>
                    <dd>{number.format(build.token_estimate)}</dd>
                  </div>
                  <div>
                    <dt>{t("chat.tokenDetail.toolSignature")}</dt>
                    <dd><code>{shortHash(build.tool_signature)}</code></dd>
                  </div>
                  <div>
                    <dt>{t("chat.tokenDetail.promptHash")}</dt>
                    <dd><code>{shortHash(build.prompt_hash)}</code></dd>
                  </div>
                </dl>
              ) : null}
            </details>
          ) : null}
          {onOpenContextTools ? (
            <button type="button" className="secondary" onClick={() => {
              setOpen(false);
              onOpenContextTools();
            }}>
              {t("chat.contextTools")}
            </button>
          ) : null}
          {usage.window !== null ? (
            <button
              type="button"
              className="context-usage__mode secondary"
              onClick={toggleMode}
            >
              {mode === "used"
                ? t("chat.usageShowRemaining")
                : t("chat.usageShowUsed")}
            </button>
          ) : null}
        </div>
      ) : null}
    </span>
  );
}
