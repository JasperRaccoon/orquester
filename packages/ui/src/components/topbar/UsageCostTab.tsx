import React, { useCallback, useEffect, useRef, useState } from "react";
import type { UsageHistoryResponse } from "@orquester/api";
import { Button, Skeleton } from "../ui";
import { getRegistryIcon } from "../../icons";
import { ApiError, type ApiClient } from "../../lib/api-client";
import {
  formatCostFigure,
  formatTokens,
  formatUsd,
  labelForModel,
  localTimeZone,
  PARTLY_UNPRICED_NOTE,
  type CostFigure
} from "../../lib/usage-history-format";
import { onUsagePricesChanged } from "../../lib/usage-prices-events";
import { useAppStore } from "../../store/app";
import { cn } from "../../lib/cn";
import { ProportionBar, TYPE_COLORS } from "../usage/UsageShareBar";
import { popoverCostFromHistory, popoverCostFromTokenRows, type PopoverCostSummary } from "./usage-cost.logic";
import { labelForAgent } from "./usage-format";

/**
 * The Cost tab's data: the Usage view's 14-day history (local days, every agent), or the older
 * `/api/usage/tokens` rows from a daemon without it (404) or while it fails. Kept per API client,
 * so one daemon's figures never show under another; refetched when the model prices change.
 * An answer taken mid-scan is shown, then asked for once more with `refresh=1` (as the view
 * does); when the history and the fallback both fail, `failed` says so instead of loading on.
 */
export function usePopoverCost(): { summary: PopoverCostSummary | null; failed: boolean; load: (force?: boolean) => void } {
  const api = useAppStore((s) => s.api);
  const usageTokens = useAppStore((s) => s.usageTokens);
  const loadUsageTokens = useAppStore((s) => s.loadUsageTokens);
  const [history, setHistory] = useState<{ api: ApiClient; data: UsageHistoryResponse } | null>(null);
  const [legacyFor, setLegacyFor] = useState<ApiClient | null>(null);
  const [failedFor, setFailedFor] = useState<ApiClient | null>(null);
  const [tokensFailedFor, setTokensFailedFor] = useState<ApiClient | null>(null);
  const seq = useRef(0);
  const loaded = useRef(false);

  const load = useCallback(
    (force = false) => {
      if (!api) return;
      loaded.current = true;
      const id = ++seq.current;
      const loadTokens = () =>
        void loadUsageTokens(force).then((ok) => {
          if (id === seq.current) setTokensFailedFor(ok ? null : api);
        });
      if (legacyFor === api) {
        loadTokens();
        return;
      }
      const fetchHistory = (forced: boolean) =>
        api.getUsageHistory("14d", localTimeZone(), forced).then(
          (data) => {
            if (id !== seq.current) return;
            setHistory({ api, data });
            setFailedFor(null);
            // Mid-scan totals may still grow: ask once more, awaiting the scan.
            if (data.scanning && !forced) fetchHistory(true);
          },
          (error: unknown) => {
            if (id !== seq.current) return;
            if (error instanceof ApiError && error.status === 404) setLegacyFor(api);
            else setFailedFor(api);
            loadTokens();
          }
        );
      fetchHistory(force);
    },
    [api, legacyFor, loadUsageTokens]
  );

  // Saved prices reprice all history: refetch what the tab has shown.
  useEffect(() => onUsagePricesChanged(() => loaded.current && load()), [load]);

  const live = history?.api === api ? history.data : null;
  const fallback = legacyFor === api || failedFor === api;
  const summary = live
    ? popoverCostFromHistory(live)
    : fallback && usageTokens
      ? popoverCostFromTokenRows(usageTokens.rows, Date.now())
      : null;
  return { summary, failed: summary === null && fallback && tokensFailedFor === api, load };
}

/** The hover note of a cost figure that is not fully priced. */
function unpricedTitle(figure: CostFigure): string | undefined {
  if (figure.unpriced === "all") return "No known price";
  return figure.unpriced === "some" ? PARTLY_UNPRICED_NOTE : undefined;
}

/** What a row's cost and tokens are made of, in the Usage view's inks. */
const KINDS = [
  { key: "input", label: "in", name: "Input", color: TYPE_COLORS.input },
  { key: "output", label: "out", name: "Output", color: TYPE_COLORS.output },
  { key: "cache", label: "cache", name: "Cache", color: TYPE_COLORS.cacheRead }
] as const;

const CostSkeleton: React.FC = () => (
  <div role="status" aria-label="Loading costs" className="animate-pulse px-3 pb-3 pt-1 motion-reduce:animate-none">
    <Skeleton className="h-7 w-24" />
    <div className="mt-5 flex h-14 items-end gap-1">
      {Array.from({ length: 14 }, (_, i) => (
        <Skeleton key={i} className={cn("flex-1", ["h-4", "h-8", "h-6", "h-11", "h-7"][i % 5])} />
      ))}
    </div>
    <Skeleton className="mt-6 w-3/5" />
    <Skeleton className="mt-3 w-2/5" />
  </div>
);

export const UsageCostTab: React.FC<{ summary: PopoverCostSummary | null; failed: boolean; load: () => void }> = ({ summary, failed, load }) => {
  // Mounted while the popover shows the tab: each opening asks for fresh figures.
  const loadRef = useRef(load);
  loadRef.current = load;
  useEffect(() => loadRef.current(), []);

  if (failed) {
    return (
      <div className="flex items-center justify-between gap-3 px-3 pb-3 pt-1 text-ui text-neutral-300">
        <span role="alert">Couldn't load costs.</span>
        <Button size="sm" variant="secondary" onClick={() => load()}>
          Retry
        </Button>
      </div>
    );
  }
  if (!summary) return <CostSkeleton />;
  if (summary.days.length === 0) {
    return (
      <p className="text-pretty px-3 pb-4 pt-2 text-ui text-neutral-400">
        No agent usage recorded yet. Costs appear after the next agent session.
      </p>
    );
  }

  const { chart, days } = summary;
  const chartMax = Math.max(...chart.map((c) => c.cost));
  return (
    <div className="pb-1">
      <div className="flex items-end justify-between gap-4 px-3 pt-1">
        <div>
          <p className="text-xs text-neutral-400">Today, estimated</p>
          <p className="mt-0.5 text-display font-semibold tabular-nums text-neutral-50" title={unpricedTitle(summary.today)}>
            {formatCostFigure(summary.today, "Unpriced")}
          </p>
        </div>
        <div className="pb-0.5 text-right">
          <p className="text-xs text-neutral-400">Last 7 days</p>
          <p className="mt-0.5 text-sm font-medium tabular-nums text-neutral-200" title={unpricedTitle(summary.week)}>
            {formatCostFigure(summary.week, "Unpriced")}
          </p>
        </div>
      </div>
      <div className="px-3 pt-4">
        <div className="flex h-14 items-end">
          {chart.map((c, i) => {
            const pct = chartMax > 0 ? (c.cost / chartMax) * 100 : 0;
            const isToday = i === chart.length - 1;
            return (
              <div
                key={c.day}
                className="group flex h-full flex-1 items-end px-px"
                title={`${c.label} · ${formatCostFigure({ usd: c.cost, unpriced: c.unpriced }, "Unpriced")}`}
              >
                <div
                  className={cn(
                    "w-full rounded-t-sm transition-colors duration-150",
                    isToday ? "bg-neutral-50" : "bg-neutral-700 can-hover:group-hover:bg-neutral-400"
                  )}
                  style={{ height: c.cost > 0 ? `max(${pct}%, 3px)` : "1px" }}
                />
              </div>
            );
          })}
        </div>
        <div className="flex justify-between pt-1 text-micro text-neutral-500">
          <span>{chart[0]?.label}</span>
          <span>Today</span>
        </div>
      </div>
      <div className="mt-2 max-h-64 overflow-y-auto overscroll-contain px-3 max-md:max-h-none">
        {days.map((d) => (
          <section key={d.day} aria-label={d.label} className="pt-3">
            <div className="flex items-baseline justify-between text-xs font-medium">
              <span className="text-neutral-400">{d.label}</span>
              <span className="tabular-nums text-neutral-300" title={unpricedTitle(d.total)}>
                {formatCostFigure(d.total)}
              </span>
            </div>
            {d.rows.map((r) => (
              <div key={`${r.agent}-${r.model}`} className="py-2" title={`${labelForAgent(r.agent)} · ${r.model}`}>
                <div className="flex items-center gap-2 text-ui">
                  <span className="shrink-0">{getRegistryIcon("agent", r.agent, 14)}</span>
                  <p className="min-w-0 flex-1 truncate text-neutral-100">{labelForModel(r.model)}</p>
                  <span className="shrink-0 font-medium tabular-nums text-neutral-100" title={unpricedTitle(r.cost)}>
                    {formatCostFigure(r.cost)}
                  </span>
                </div>
                {r.split && (
                  <ProportionBar
                    label="Cost by type"
                    format={formatUsd}
                    className="mt-1.5 h-1"
                    segments={KINDS.map((k) => ({ label: k.name, value: r.split![k.key], color: k.color }))}
                  />
                )}
                <p className="mt-1.5 flex flex-wrap gap-x-3 text-xs tabular-nums text-neutral-400">
                  {KINDS.map((k) => (
                    <span key={k.key} className="inline-flex items-center gap-1.5">
                      <span aria-hidden className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: k.color }} />
                      {formatTokens(r[k.key])} {k.label}
                    </span>
                  ))}
                </p>
              </div>
            ))}
          </section>
        ))}
      </div>
      <p className="mt-2 text-pretty px-3 pb-1 pt-1 text-xs text-neutral-500">
        At API prices, prompt cache included. A subscription isn't billed per token.
        {summary.hasUnpriced && " — has no known price; a + marks a cost that leaves out usage with none."}
      </p>
    </div>
  );
};
