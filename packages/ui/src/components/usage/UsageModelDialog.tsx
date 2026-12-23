import React from "react";

import { getRegistryIcon } from "../../icons/registry-icons";
import { formatCount, formatPercent, formatTokens, formatUsd, formatUsdTick } from "../../lib/usage-history-format";
import { Button } from "../ui/button";
import { Modal, ModalCloseButton } from "../ui/modal";
import { labelForAgent } from "../topbar/usage-format";
import { UsageChart } from "./UsageChart";
import { costTypeSegments, speedCostSegments, speedPremiumAside, tokenTypeSegments, UsageShareBar } from "./UsageShareBar";
import type { UsageModelDetail } from "./usage-view.logic";

/** One model's drill-down: its figures, its own trend, and how its cost and tokens split. */
export const UsageModelDialog: React.FC<{
  detail: UsageModelDetail | null;
  periods: readonly string[];
  resolution: "hour" | "day";
  timeZone: string;
  onClose: () => void;
  onSetPrice: (model: string) => void;
}> = ({ detail, periods, resolution, timeZone, onClose, onSetPrice }) => (
  <Modal open={detail !== null} onClose={onClose} className="max-w-3xl flex-col">
    {detail ? (
      <ModelDialogBody
        detail={detail}
        periods={periods}
        resolution={resolution}
        timeZone={timeZone}
        onClose={onClose}
        onSetPrice={onSetPrice}
      />
    ) : null}
  </Modal>
);

const ModelDialogBody: React.FC<{
  detail: UsageModelDetail;
  periods: readonly string[];
  resolution: "hour" | "day";
  timeZone: string;
  onClose: () => void;
  onSetPrice: (model: string) => void;
}> = ({ detail, periods, resolution, timeZone, onClose, onSetPrice }) => {
  // The cost leads (or the tokens, when no price is known); the rest is its small print.
  const lead = detail.costUnknown
    ? { value: formatTokens(detail.processed), unit: "tokens, no known price" }
    : { value: formatUsd(detail.costUsd), unit: "estimated cost" };
  const facts = [
    detail.costUnknown ? null : { label: "Tokens", value: formatTokens(detail.processed) },
    detail.perMillionUsd === null ? null : { label: "Per 1M tokens", value: formatUsd(detail.perMillionUsd) },
    detail.cacheHitRate === null ? null : { label: "Cache hit", value: formatPercent(detail.cacheHitRate) }
  ].filter((fact): fact is { label: string; value: string } => fact !== null);
  const share =
    detail.costShare !== null ? `${formatPercent(detail.costShare)} of cost` : `${formatPercent(detail.tokenShare)} of tokens`;
  const hasSpeed = detail.costBySpeed.fast + detail.costBySpeed.ultrafast > 0;
  const chartNoun = detail.chartMetric === "cost" ? "cost" : "processed tokens";
  return (
    <div className="flex min-h-0 w-full flex-col">
      <header className="flex items-start justify-between gap-3 border-b border-neutral-800 px-4 py-3.5 sm:px-5 sm:py-4">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className="shrink-0">{getRegistryIcon("agent", detail.agent, 18)}</span>
            <h2 className="min-w-0 text-read font-medium text-neutral-50 [overflow-wrap:anywhere]">
              {detail.model}
            </h2>
          </div>
          <p className="mt-1 text-xs text-neutral-400">
            {labelForAgent(detail.agent)} · {share}
            {detail.sessions > 0 ? ` · ${formatCount(detail.sessions)} ${detail.sessions === 1 ? "session" : "sessions"}` : ""}
          </p>
        </div>
        <ModalCloseButton onClose={onClose} />
      </header>
      <div className="flex min-h-0 flex-col gap-7 overflow-y-auto overscroll-contain px-4 py-4 sm:px-5 sm:py-5">
        <div className="flex flex-wrap items-end justify-between gap-x-8 gap-y-3">
          <p className="flex min-w-0 flex-wrap items-baseline gap-x-2">
            <span className="text-display font-medium tabular-nums text-neutral-50 [overflow-wrap:anywhere]">{lead.value}</span>
            <span className="text-ui text-neutral-400">{lead.unit}</span>
          </p>
          {facts.length > 0 ? (
            <dl className="flex flex-wrap gap-x-6 gap-y-2 pb-1">
              {facts.map((fact) => (
                <div key={fact.label} className="flex items-baseline gap-1.5 text-ui">
                  <dt className="text-neutral-500">{fact.label}</dt>
                  <dd className="tabular-nums text-neutral-200">{fact.value}</dd>
                </div>
              ))}
            </dl>
          ) : null}
        </div>
        {/* An unpriced model's cost is unknown, not zero: its trend shows tokens. */}
        <div className="flex flex-col gap-2">
          <h3 className="text-xs font-medium text-neutral-300">
            {resolution === "hour" ? "Hourly" : "Daily"} {chartNoun}
          </h3>
          <UsageChart
            periods={periods}
            resolution={resolution}
            timeZone={timeZone}
            series={[{ agent: detail.agent, values: detail.values, unpriced: detail.unpriced }]}
            format={detail.chartMetric === "cost" ? formatUsd : formatTokens}
            formatTick={detail.chartMetric === "cost" ? formatUsdTick : undefined}
            ariaLabel={`${resolution === "hour" ? "Hourly" : "Daily"} ${chartNoun} for ${detail.model}`}
            heightClass="h-40 sm:h-44"
          />
        </div>
        <div className="grid gap-x-10 gap-y-7 sm:grid-cols-2">
          {detail.costUnknown ? null : <UsageShareBar label="Cost by type" segments={costTypeSegments(detail.costByType)} format={formatUsd} />}
          <UsageShareBar label="Tokens by type" segments={tokenTypeSegments(detail.tokens)} format={formatTokens} />
          {hasSpeed ? (
            <UsageShareBar
              label="Cost by speed"
              segments={speedCostSegments(detail.costBySpeed)}
              format={formatUsd}
              aside={speedPremiumAside(detail.speedPremiumUsd)}
            />
          ) : null}
        </div>
      </div>
      {detail.unpricedTokens > 0 ? (
        <footer className="flex flex-wrap items-center justify-between gap-3 border-t border-neutral-800 px-4 py-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] sm:px-5">
          <span className="text-xs text-neutral-400">
            <span className="tabular-nums text-neutral-200">{formatTokens(detail.unpricedTokens)}</span> tokens have no known price
          </span>
          <Button
            size="sm"
            onClick={() => {
              // The editor opens first, in the same commit as this dialog closes, and takes focus
              // in; closing first would hand focus back to the row behind the editor's backdrop.
              onSetPrice(detail.model);
              onClose();
            }}
          >
            Set price
          </Button>
        </footer>
      ) : null}
    </div>
  );
};
