"use client";

import { TokensIcon } from "@radix-ui/react-icons";
import { useEffect, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import type { ChatMessage } from "../lib/rove-state";
import { formatPruningBytes, promptPruningSummary } from "./prompt-pruning";
import { messageTokenBreakdown } from "./token-detail";

function formatNumber(value: number): string {
  return new Intl.NumberFormat("en-US").format(value);
}

/**
 * A hash is only ever compared for equality, so the popover shows enough of it
 * to be that comparison — the same 8…4 elision the authorization panel gives
 * call ids, rather than a second shortening rule to drift apart.
 */
function shortHash(value: string): string {
  return value.length <= 12 ? value : `${value.slice(0, 8)}…${value.slice(-4)}`;
}

/**
 * U12: one assistant message's token burn behind a ghost affordance.
 *
 * The button only exists for a message that actually carries usage — a
 * streaming tail or a provider that reported nothing renders no affordance,
 * never a popover of zeroes. The compact rows split the prompt into the part
 * the provider served from cache and the part it read fresh; the collapsed
 * "more parameters" region carries the build identity (prompt hash, tool
 * signature, history counts) and the turn's pruning facts when the build
 * recorded them — the same reads `MessageEvidence` makes, in a fraction of
 * the space, rather than a parallel evidence pipeline.
 */
export function TokenDetailPopover({ message }: { message: ChatMessage }) {
  const { t } = useCopy();
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLSpanElement>(null);
  const breakdown = messageTokenBreakdown(message.usage);
  const build = message.promptBuild;
  const pruning = promptPruningSummary(build?.pruning);
  const hasParameters = build !== undefined || pruning !== null;

  // The same dismiss idiom as the other disclosure surfaces (issue #32): an
  // outside pointer or Escape closes the popover and the trigger stays put.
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

  if (breakdown === null) {
    return null;
  }

  const label = t("chat.tokenDetail.open");

  return (
    <span className="token-detail-root" ref={rootRef}>
      <button
        type="button"
        className="ghost icon-button"
        onClick={() => setOpen((value) => !value)}
        aria-label={label}
        aria-expanded={open}
        aria-haspopup="dialog"
        title={label}
      >
        <TokensIcon />
      </button>
      {open ? (
        <div
          className="token-detail-popover"
          role="dialog"
          aria-label={t("chat.tokenDetail.title")}
        >
          <dl className="token-detail__facts">
            <div>
              <dt>{t("chat.tokenDetail.total")}</dt>
              <dd>{formatNumber(breakdown.total)}</dd>
            </div>
            <div>
              <dt>{t("chat.tokenDetail.prompt")}</dt>
              <dd>{formatNumber(breakdown.prompt)}</dd>
            </div>
            {/* The uncached/cached split only exists when the provider reported
                cache reads; absent is not a measured zero, so neither row is
                drawn for a provider that never said. */}
            {breakdown.cached !== null ? (
              <>
                <div>
                  <dt>{t("chat.tokenDetail.uncached")}</dt>
                  <dd>{formatNumber(breakdown.uncached)}</dd>
                </div>
                <div>
                  <dt>{t("chat.tokenDetail.cached")}</dt>
                  <dd>{formatNumber(breakdown.cached)}</dd>
                </div>
              </>
            ) : null}
            <div>
              <dt>{t("chat.tokenDetail.completion")}</dt>
              <dd>{formatNumber(breakdown.completion)}</dd>
            </div>
            {breakdown.cacheRatio !== null ? (
              <div>
                <dt>{t("chat.tokenDetail.cacheHit")}</dt>
                <dd>{t("chat.tokenDetail.cacheHitValue", {
                  percent: Math.round(breakdown.cacheRatio * 100),
                })}</dd>
              </div>
            ) : null}
          </dl>
          {hasParameters ? (
            <details className="token-detail__more">
              <summary>{t("chat.tokenDetail.more")}</summary>
              <dl className="token-detail__facts">
                {build ? (
                  <>
                    <div>
                      <dt>{t("chat.tokenDetail.promptHash")}</dt>
                      <dd><code>{shortHash(build.prompt_hash)}</code></dd>
                    </div>
                    <div>
                      <dt>{t("chat.tokenDetail.toolSignature")}</dt>
                      <dd><code>{shortHash(build.tool_signature)}</code></dd>
                    </div>
                    <div>
                      <dt>{t("chat.tokenDetail.history")}</dt>
                      <dd>
                        {t("inspector.historyIncluded", {
                          included: formatNumber(build.included_history_messages),
                          dropped: formatNumber(build.dropped_history_messages),
                        })}
                      </dd>
                    </div>
                    <div>
                      <dt>{t("inspector.contextEstimate")}</dt>
                      <dd>{formatNumber(build.token_estimate)}</dd>
                    </div>
                  </>
                ) : null}
                {/* Pruning facts belong to the compaction request this turn
                    made — the same scoping the evidence panel spells out. */}
                {pruning && pruning.elidedToolResults > 0 ? (
                  <div>
                    <dt>{t("inspector.prunedTools")}</dt>
                    <dd>
                      {t("inspector.prunedToolsValue", {
                        count: formatNumber(pruning.elidedToolResults),
                        size: formatPruningBytes(pruning.elidedBytes),
                      })}
                    </dd>
                  </div>
                ) : null}
                {pruning && pruning.omittedMessages > 0 ? (
                  <div>
                    <dt>{t("inspector.prunedOmitted")}</dt>
                    <dd>
                      {t("inspector.prunedOmittedValue", {
                        count: formatNumber(pruning.omittedMessages),
                        size: formatPruningBytes(pruning.omittedBytes),
                      })}
                    </dd>
                  </div>
                ) : null}
                {pruning && pruning.policy !== null ? (
                  <div>
                    <dt>{t("inspector.pruningPolicy")}</dt>
                    <dd>
                      {pruning.policyKnown
                        ? pruning.policy
                        : t("inspector.pruningPolicyUnknown")}
                    </dd>
                  </div>
                ) : null}
              </dl>
            </details>
          ) : null}
        </div>
      ) : null}
    </span>
  );
}
