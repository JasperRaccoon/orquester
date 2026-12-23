import React from "react";

import { cn } from "../../lib/cn";
import { formatPercent, formatTokens, formatUsd } from "../../lib/usage-history-format";
import type { UsageMetric } from "./types";
import { ProportionBar, TYPE_COLORS } from "./UsageShareBar";
import type { UsageView } from "./usage-view.logic";

const NUM = "px-2 py-2 text-right text-ui tabular-nums";

/**
 * What the usage was made of: one table for tokens and money by token type (their two bars are
 * the same rows, drawn), and the few figures that explain it, as facts rather than tiles.
 */
export const UsageComposition: React.FC<{ view: UsageView; metric: UsageMetric; hourly: boolean; figures: string }> = ({
  view,
  metric,
  hourly,
  figures
}) => {
  const t = view.totals;
  const costSum = Object.values(t.costByType).reduce((sum, v) => sum + v, 0);
  const rows = [
    { key: "cacheRead", label: "Cache reads", tokens: t.tokens.cacheRead, cost: t.costByType.cacheRead },
    { key: "input", label: "New input", tokens: t.tokens.input, cost: t.costByType.input },
    { key: "cacheWrite", label: "Cache writes", tokens: t.tokens.cacheWrite, cost: t.costByType.cacheWrite },
    { key: "output", label: "Output", tokens: t.tokens.output, cost: t.costByType.output },
    { key: "other", label: "Not itemised", tokens: 0, cost: t.costByType.other }
  ].filter((r) => r.tokens > 0 || r.cost > 0) as { key: keyof typeof TYPE_COLORS; label: string; tokens: number; cost: number }[];
  const bars = [
    { label: "Tokens", format: formatTokens, segments: rows.map((r) => ({ label: r.label, value: r.tokens, color: TYPE_COLORS[r.key] })) },
    { label: "Cost", format: formatUsd, segments: rows.map((r) => ({ label: r.label, value: r.cost, color: TYPE_COLORS[r.key] })) }
  ].filter((b) => b.segments.some((s) => s.value > 0));
  if (metric === "cost") bars.reverse();
  const paidSpeed = t.costBySpeed.fast + t.costBySpeed.ultrafast;

  const facts: { label: string; value: string; note?: string }[] = [
    {
      label: `Tokens per active ${hourly ? "hour" : "day"}`,
      value: formatTokens(t.processedPerActivePeriod),
      note: `${t.activePeriods} active ${hourly ? "hours" : "days"}`
    },
    { label: "Input read from cache", value: formatPercent(t.cachedInputShare), note: `${formatTokens(t.tokens.cacheRead)} tokens` },
    { label: "Saved by caching", value: formatUsd(t.cacheSavingsUsd), note: "against full input rates" },
    { label: "Reasoning", value: formatTokens(t.tokens.reasoning), note: "part of output" }
  ];
  if (paidSpeed > 0) {
    facts.push({
      label: "Fast modes",
      value: formatUsd(paidSpeed),
      note: [
        costSum > 0 ? `${formatPercent(paidSpeed / costSum)} of cost` : null,
        t.speedPremiumUsd >= 0.005 ? `${formatUsd(t.speedPremiumUsd)} over standard rates` : null
      ]
        .filter(Boolean)
        .join(", ")
    });
  }
  if (t.unpricedTokens > 0) {
    facts.push({ label: "No known price", value: formatTokens(t.unpricedTokens), note: `${formatPercent(t.unpricedShare)} of tokens, left out of cost` });
  }

  return (
    <div className="grid gap-x-12 gap-y-9 lg:grid-cols-[minmax(0,1.35fr)_minmax(0,1fr)]">
      <section className="min-w-0">
        <h2 className="mb-3 text-sm font-medium text-neutral-100">By token type</h2>
        <div className={cn("flex flex-col gap-2", figures)}>
          {bars.map((bar) => (
            <div key={bar.label} className="flex items-center gap-3">
              <span className="w-12 shrink-0 text-xs text-neutral-400">{bar.label}</span>
              <ProportionBar label={`${bar.label} by type`} segments={bar.segments} format={bar.format} className="flex-1" />
            </div>
          ))}
        </div>
        <table className="mt-3 w-full text-left">
          <thead>
            <tr className="border-b border-neutral-800 text-xs text-neutral-500">
              <th className="w-full py-1.5 pr-2 font-normal">Type</th>
              <th className="px-2 py-1.5 text-right font-normal">Tokens</th>
              <th className="px-2 py-1.5 text-right font-normal max-sm:hidden">Share</th>
              <th className="px-2 py-1.5 text-right font-normal max-sm:pr-0">Cost</th>
              <th className="py-1.5 pl-2 text-right font-normal max-sm:hidden">Share</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.key} className="border-b border-neutral-800/60 last:border-b-0">
                <td className="py-2 pr-2 text-ui text-neutral-200">
                  <span className="flex items-center gap-2">
                    <span aria-hidden className="h-2 w-2 shrink-0 rounded-[2px]" style={{ backgroundColor: TYPE_COLORS[r.key] }} />
                    {r.label}
                  </span>
                </td>
                <td className={cn(NUM, metric === "tokens" ? "text-neutral-100" : "text-neutral-400", figures)}>{r.tokens > 0 ? formatTokens(r.tokens) : "—"}</td>
                <td className={cn(NUM, "text-neutral-500 max-sm:hidden", figures)}>{r.tokens > 0 && t.processed > 0 ? formatPercent(r.tokens / t.processed) : "—"}</td>
                <td className={cn(NUM, "max-sm:pr-0", metric === "cost" ? "text-neutral-100" : "text-neutral-400", figures)}>{r.cost > 0 ? formatUsd(r.cost) : "—"}</td>
                <td className={cn(NUM, "pr-0 text-neutral-500 max-sm:hidden", figures)}>{r.cost > 0 && costSum > 0 ? formatPercent(r.cost / costSum) : "—"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </section>
      <section className="min-w-0">
        <h2 className="mb-1 text-sm font-medium text-neutral-100">Efficiency</h2>
        <dl className="divide-y divide-neutral-800/50">
          {facts.map((f) => (
            <div key={f.label} className="flex min-w-0 items-baseline justify-between gap-4 py-2">
              <dt className="min-w-0 text-ui text-neutral-300">
                {f.label}
                {f.note ? <span className="block text-xs text-neutral-500">{f.note}</span> : null}
              </dt>
              <dd className={cn("shrink-0 text-ui font-medium tabular-nums text-neutral-100", figures)}>{f.value}</dd>
            </div>
          ))}
        </dl>
      </section>
    </div>
  );
};
