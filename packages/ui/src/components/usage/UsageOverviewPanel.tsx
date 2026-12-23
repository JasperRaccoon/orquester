import React, { useMemo, useState } from "react";
import { Info } from "lucide-react";

import type { UsageHistoryResponse } from "@orquester/api";

import { getRegistryIcon } from "../../icons/registry-icons";
import { cn } from "../../lib/cn";
import { agentColor, formatCount, formatPercent, formatTokens, formatUsd, formatUsdTick, formatWindow } from "../../lib/usage-history-format";
import { labelForAgent } from "../topbar/usage-format";
import { Skeleton } from "../ui";
import type { UsageMetric, UsageOverviewPanelProps } from "./types";
import { UsageBreakdown } from "./UsageBreakdown";
import { UsageChart } from "./UsageChart";
import { UsageComposition } from "./UsageComposition";
import { UsageLimitsGlance } from "./UsageLimitsGlance";
import { UsageModelDialog } from "./UsageModelDialog";
import { deriveModelDetail, deriveUsageView, type UsageAgentRow, type UsageView } from "./usage-view.logic";

/** Kept figures fade (after a beat, so a quick answer never flickers) while newer data loads. */
function figureClass(loading: boolean): string {
  return cn("transition-opacity", loading && "opacity-40 delay-150");
}

const plural = (n: number, one: string) => `${formatCount(n)} ${n === 1 ? one : `${one}s`}`;
const noop = () => {};

/**
 * The Cost / Tokens tabs. The lead answers three things at once: how much (the total), on what
 * (each agent, which is also the chart's legend) and whether a limit is near (the glance beside
 * it). Below it, the evidence: the breakdown, then what the tokens were.
 */
export const UsageOverviewPanel: React.FC<UsageOverviewPanelProps> = ({
  data,
  metric,
  hiddenAgents,
  loading,
  breakdown,
  onBreakdownChange,
  onSetPrice,
  onOpenLimits
}) => {
  const view = useMemo(() => deriveUsageView(data, metric, hiddenAgents), [data, metric, hiddenAgents]);
  const [selectedModel, setSelectedModel] = useState<string | null>(null);
  const [pointedAgent, setPointedAgent] = useState<string | null>(null);
  const detail = useMemo(
    () => (selectedModel === null ? null : deriveModelDetail(data, selectedModel, metric, hiddenAgents)),
    [data, selectedModel, metric, hiddenAgents]
  );
  const figures = figureClass(loading);
  const hourly = data.resolution === "hour";
  const format = metric === "cost" ? formatUsd : formatTokens;
  const chartTitle = `${hourly ? "Hourly" : "Daily"} ${metric === "cost" ? "cost" : "tokens"} by agent`;
  const idle = view.agentRows.length === 0;

  return (
    <div aria-busy={loading} className="flex flex-col gap-10">
      <div className="flex flex-col gap-8 lg:flex-row lg:gap-12">
        <section aria-label="Total" className="flex min-w-0 flex-1 flex-col gap-6">
          <div className="flex flex-wrap items-start gap-x-10 gap-y-4">
            <Lead view={view} data={data} metric={metric} hourly={hourly} figures={figures} />
            {idle ? null : (
              <ul className="grid min-w-0 flex-1 grid-cols-1 gap-x-4 gap-y-1 max-sm:basis-full sm:grid-cols-[repeat(auto-fit,minmax(7.25rem,1fr))] sm:gap-y-3">
                {view.agentRows.map((row) => (
                  <AgentFigure
                    key={row.agent}
                    row={row}
                    metric={metric}
                    figures={figures}
                    faded={pointedAgent !== null && pointedAgent !== row.agent}
                    onPoint={setPointedAgent}
                  />
                ))}
              </ul>
            )}
          </div>
          <div className={cn("relative", figures)}>
            <h2 className="sr-only">{chartTitle}</h2>
            <UsageChart
              periods={data.periods}
              resolution={data.resolution}
              timeZone={data.timeZone}
              series={view.series}
              format={format}
              formatTick={metric === "cost" ? formatUsdTick : undefined}
              ariaLabel={chartTitle}
              heightClass="h-52 sm:h-64 short:!h-44"
              highlight={view.agentRows.length > 1 ? pointedAgent : null}
            />
            {idle ? (
              <p className="pointer-events-none absolute inset-x-0 top-1/3 pl-12 text-center text-ui text-neutral-400">
                No activity in this period.
              </p>
            ) : null}
          </div>
        </section>
        <UsageLimitsGlance hiddenAgents={hiddenAgents} onOpen={onOpenLimits ?? noop} className="lg:w-60 lg:shrink-0" />
      </div>

      {idle ? null : (
        <UsageBreakdown
          view={view}
          metric={metric}
          resolution={data.resolution}
          timeZone={data.timeZone}
          mode={breakdown}
          onModeChange={onBreakdownChange}
          onSelectModel={setSelectedModel}
          figures={figures}
        />
      )}

      {view.totals.processed > 0 ? <UsageComposition view={view} metric={metric} hourly={hourly} figures={figures} /> : null}

      <Footnotes data={data} view={view} />

      <UsageModelDialog
        detail={detail}
        periods={data.periods}
        resolution={data.resolution}
        timeZone={data.timeZone}
        onClose={() => setSelectedModel(null)}
        onSetPrice={onSetPrice}
      />
    </div>
  );
};

const Lead: React.FC<{
  view: UsageView;
  data: UsageHistoryResponse;
  metric: UsageMetric;
  hourly: boolean;
  figures: string;
}> = ({ view, data, metric, hourly, figures }) => {
  const { totals } = view;
  const unknownTotal = metric === "cost" && totals.costUsd === null;
  const unpricedNote = `Excludes ${formatPercent(totals.unpricedShare)} of tokens with no known price`;
  const perPeriod =
    totals.activePeriods === 0
      ? null
      : metric === "cost"
        ? unknownTotal
          ? null
          : formatUsd((totals.costUsd ?? 0) / totals.activePeriods)
        : formatTokens(totals.processedPerActivePeriod);
  return (
    <div className="flex min-w-0 flex-col">
      <span data-usage-window className="text-xs tabular-nums text-neutral-400">
        {formatWindow(data.periods, data.resolution, data.timeZone)}
      </span>
      <span className={cn("mt-1 inline-flex items-center gap-1.5", figures)}>
        <span className={cn("text-display font-semibold [overflow-wrap:anywhere]", unknownTotal ? "text-neutral-400" : "text-neutral-50")}>
          {metric === "cost" ? (unknownTotal ? "Unpriced" : formatUsd(totals.costUsd)) : formatTokens(totals.processed)}
        </span>
        {metric === "cost" && totals.unpricedTokens > 0 ? (
          <span
            role="img"
            tabIndex={0}
            aria-label={unpricedNote}
            title={unpricedNote}
            className="inline-flex cursor-help rounded text-neutral-500 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-accent can-hover:hover:text-neutral-300"
          >
            <Info size={14} aria-hidden />
          </span>
        ) : null}
      </span>
      <span className="mt-1 text-xs text-neutral-400">
        {metric === "cost" ? "API estimate" : "tokens processed"}
        {perPeriod ? (
          <span className={cn("tabular-nums", figures)}>
            {" · "}
            {perPeriod} per active {hourly ? "hour" : "day"}
          </span>
        ) : null}
        <span className={cn("block tabular-nums", figures)}>{plural(totals.sessions, "session")}</span>
      </span>
    </div>
  );
};

/** One agent: its figure, its share, and the colour of its part of every column. */
const AgentFigure: React.FC<{
  row: UsageAgentRow;
  metric: UsageMetric;
  figures: string;
  faded: boolean;
  onPoint: (agent: string | null) => void;
}> = ({ row, metric, figures, faded, onPoint }) => {
  const unpriced = row.costUsd === null;
  const value = metric === "cost" ? (unpriced ? "Unpriced" : formatUsd(row.costUsd)) : formatTokens(row.processed);
  const share = metric === "cost" ? row.costShare : row.tokenShare;
  const other = metric === "cost" ? `${formatTokens(row.processed)} tokens` : unpriced ? "Unpriced" : formatUsd(row.costUsd);
  return (
    <li
      onPointerEnter={(event) => event.pointerType === "mouse" && onPoint(row.agent)}
      onPointerLeave={() => onPoint(null)}
      title={`${plural(row.sessions, "session")} · ${other}`}
      className={cn(
        "flex min-w-0 items-center justify-between gap-3 transition-opacity duration-150 max-sm:min-h-8 sm:flex-col sm:items-start sm:justify-start sm:gap-0.5",
        faded && "opacity-40"
      )}
    >
      <span className="flex min-w-0 items-center gap-2 text-ui text-neutral-300 sm:text-xs">
        <span aria-hidden className="h-2 w-2 shrink-0 rounded-[2px]" style={{ backgroundColor: agentColor(row.agent) }} />
        <span className="shrink-0 sm:hidden">{getRegistryIcon("agent", row.agent, 14)}</span>
        <span className="truncate">{labelForAgent(row.agent)}</span>
      </span>
      <span className={cn("flex shrink-0 items-baseline gap-2 tabular-nums sm:pl-4", figures)}>
        <span className={cn("text-sm font-medium", unpriced && metric === "cost" ? "text-neutral-400" : "text-neutral-50")}>{value}</span>
        {share === null ? null : <span className="text-xs text-neutral-400 max-sm:w-10 max-sm:text-right">{formatPercent(share)}</span>}
      </span>
      <span className={cn("hidden text-xs tabular-nums text-neutral-500 sm:block sm:pl-4", figures)}>{other}</span>
    </li>
  );
};

function orquesterOnlyNote(data: UsageHistoryResponse, view: UsageView): string | null {
  const chatsOnly = new Set(data.sources.filter((s) => s.scope === "orquester-chats").map((s) => s.agent));
  const agents = view.agents.filter((a) => chatsOnly.has(a) || a === "grok" || a === "opencode");
  if (agents.length === 0) return null;
  const names = agents.map(labelForAgent);
  const list = names.length === 1 ? names[0]! : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]!}`;
  return `${list} count${names.length === 1 ? "s" : ""} only Orquester chats.`;
}

function recordedSinceNote(data: UsageHistoryResponse): string | null {
  if (!data.recordedSince) return null;
  const recorded = Date.parse(data.recordedSince);
  const since = Date.parse(data.since);
  if (!Number.isFinite(recorded) || !Number.isFinite(since) || recorded <= since) return null;
  let date: string;
  try {
    date = new Date(recorded).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric", timeZone: data.timeZone });
  } catch {
    date = new Date(recorded).toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" });
  }
  return `Claude Code keeps transcripts for 30 days; Orquester has recorded usage since ${date}.`;
}

const Footnotes: React.FC<{ data: UsageHistoryResponse; view: UsageView }> = ({ data, view }) => {
  const notes = [
    "API-equivalent estimate at list prices, including prompt-cache reads and writes. Subscription usage isn't billed per token.",
    orquesterOnlyNote(data, view),
    recordedSinceNote(data)
  ].filter((n): n is string => n !== null);
  return (
    <footer className="flex max-w-[72ch] flex-col gap-1 text-xs leading-relaxed text-neutral-500">
      {notes.map((n) => (
        <p key={n}>{n}</p>
      ))}
    </footer>
  );
};

/** First-load placeholder in the shape of {@link UsageOverviewPanel}. */
export const UsageOverviewSkeleton: React.FC = () => (
  <div role="status" aria-label="Loading usage" className="flex animate-pulse flex-col gap-10 motion-reduce:animate-none">
    <div className="flex flex-col gap-8 lg:flex-row lg:gap-12">
      <div className="flex min-w-0 flex-1 flex-col gap-6">
        <div className="flex flex-wrap items-start gap-x-10 gap-y-4">
          <div className="flex flex-col gap-2.5">
            <Skeleton className="h-3 w-28" />
            <Skeleton className="h-6 w-36" />
            <Skeleton className="h-3 w-40" />
          </div>
          <div className="flex flex-1 gap-6 max-sm:hidden">
            {[0, 1].map((i) => (
              <div key={i} className="flex flex-1 flex-col gap-2.5">
                <Skeleton className="w-20" />
                <Skeleton className="h-4 w-24" />
              </div>
            ))}
          </div>
        </div>
        {/* The columns' own shape, low to the baseline: a chart is coming, not a picture. */}
        <div aria-hidden className="flex h-52 items-end gap-1.5 border-b border-neutral-800 pl-12 sm:h-64">
          {[30, 44, 26, 58, 40, 66, 34, 52, 72, 38, 60, 46, 28, 54].map((h, i) => (
            <span key={i} className="flex-1 rounded-t-[3px] bg-neutral-800/70" style={{ height: `${h}%` }} />
          ))}
        </div>
      </div>
    </div>
    <div className="flex flex-col gap-4">
      <Skeleton className="h-4 w-24" />
      {[0, 1, 2, 3, 4].map((i) => (
        <div key={i} className="flex items-center justify-between gap-4 py-1">
          <Skeleton className="w-1/3" />
          <Skeleton className="w-24" />
        </div>
      ))}
    </div>
  </div>
);
