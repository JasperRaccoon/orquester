import React from "react";

import { getRegistryIcon } from "../../icons/registry-icons";
import { cn } from "../../lib/cn";
import { agentColor, formatCount, formatPercent, formatPeriodLong, formatTokens, formatUsd } from "../../lib/usage-history-format";
import { SegmentedControl } from "../settings/primitives";
import { labelForAgent } from "../topbar/usage-format";
import type { UsageBreakdownMode, UsageMetric } from "./types";
import type { UsageView } from "./usage-view.logic";

const TH = "px-3 py-2 font-normal";
const ROW = "border-b border-neutral-800/60 last:border-b-0 transition-colors duration-150 can-hover:hover:bg-neutral-900";
const TD = "px-3 py-2.5 text-ui tabular-nums";
/** The first and last columns line up with the page's edges. */
const FIRST = "pl-0 text-left";
const LAST = "pr-0";
/** A first column that stays put, opaque, while a wide table scrolls sideways under it. */
const PINNED = "sticky left-0 z-[1] bg-neutral-950";

const Empty: React.FC<{ colSpan: number }> = ({ colSpan }) => (
  <tr>
    <td colSpan={colSpan} className="py-10 text-center text-ui text-neutral-400">
      No activity in this period.
    </td>
  </tr>
);

const Unpriced: React.FC = () => <span className="text-neutral-400">Unpriced</span>;

/** A row's figure against the largest one: bars on one baseline, so rows compare at a glance. */
const Bar: React.FC<{ share: number; color: string; className?: string }> = ({ share, color, className }) => (
  <div aria-hidden className={cn("h-1.5", className)}>
    {share > 0 ? (
      <div
        className="h-full rounded-r-full transition-[width] duration-300 ease-out-expo motion-reduce:transition-none"
        style={{ width: `max(0.25rem, ${share * 100}%)`, backgroundColor: color }}
      />
    ) : null}
  </div>
);

export const UsageBreakdown: React.FC<{
  view: UsageView;
  metric: UsageMetric;
  resolution: "hour" | "day";
  timeZone: string;
  mode: UsageBreakdownMode;
  onModeChange: (mode: UsageBreakdownMode) => void;
  onSelectModel: (key: string) => void;
  /** Figures dim while newer data loads. */
  figures: string;
}> = ({ view, metric, resolution, timeZone, mode, onModeChange, onSelectModel, figures }) => (
  <section className="min-w-0">
    <div className="mb-2 flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
      <h2 className="text-sm font-medium text-neutral-100">Breakdown</h2>
      <SegmentedControl<UsageBreakdownMode>
        size="xs"
        ariaLabel="Usage breakdown"
        value={mode}
        onChange={onModeChange}
        options={[
          { value: "model", label: "Model" },
          { value: "period", label: resolution === "hour" ? "Hour" : "Day" },
          { value: "project", label: "Project" }
        ]}
      />
    </div>
    <div key={mode} className="animate-fade-in motion-reduce:animate-none">
      {mode === "model" ? (
        <ModelTable view={view} metric={metric} onSelectModel={onSelectModel} figures={figures} />
      ) : mode === "period" ? (
        <PeriodTable view={view} resolution={resolution} timeZone={timeZone} figures={figures} />
      ) : (
        <ProjectTable view={view} metric={metric} figures={figures} />
      )}
    </div>
  </section>
);

const HeadRow: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <tr className={cn("border-b border-neutral-800 text-right text-xs text-neutral-500", className)}>{children}</tr>
);

/** The chosen metric's column reads strongest; the other one is context. */
const tone = (on: boolean) => (on ? "font-medium text-neutral-50" : "text-neutral-400");

const ModelTable: React.FC<{
  view: UsageView;
  metric: UsageMetric;
  onSelectModel: (key: string) => void;
  figures: string;
}> = ({ view, metric, onSelectModel, figures }) => {
  const peak = view.models.reduce((max, m) => Math.max(max, m.value), 0);
  return (
    <table className="w-full text-left">
      <thead>
        <HeadRow>
          <th className={cn(TH, FIRST, "sm:w-[34%]")}>Model</th>
          <th className={cn(TH, "hidden w-full sm:table-cell")}>
            <span className="sr-only">Share of the largest</span>
          </th>
          <th className={TH}>Cost</th>
          <th className={cn(TH, "hidden sm:table-cell")}>Share</th>
          <th className={cn(TH, LAST)}>Tokens</th>
        </HeadRow>
      </thead>
      <tbody>
        {view.models.length === 0 ? (
          <Empty colSpan={5} />
        ) : (
          view.models.map((m) => {
            const share = metric === "cost" ? m.costShare : m.tokenShare;
            const ofPeak = peak > 0 ? m.value / peak : 0;
            return (
              <tr key={m.key} className={cn(ROW, "relative whitespace-nowrap text-right has-[:focus-visible]:bg-neutral-900")}>
                <td className={cn(TD, FIRST, "whitespace-normal")}>
                  <button
                    type="button"
                    data-usage-model={m.model}
                    onClick={() => onSelectModel(m.key)}
                    title={`${labelForAgent(m.agent)} · ${m.model}`}
                    className={cn(
                      "flex min-w-0 items-center gap-2.5 text-left text-ui text-neutral-100 outline-none after:absolute after:inset-0 after:content-['']",
                      "focus-visible:after:rounded-md focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-accent"
                    )}
                  >
                    <span className="shrink-0">{getRegistryIcon("agent", m.agent, 14)}</span>
                    {/* Breaks at the model name's hyphens first, mid-word only when it must. */}
                    <span className="min-w-0 font-medium [overflow-wrap:anywhere]">{m.model}</span>
                  </button>
                  <Bar share={ofPeak} color={agentColor(m.agent)} className={cn("mt-2 h-1 sm:hidden", figures)} />
                </td>
                <td className="hidden px-3 align-middle sm:table-cell">
                  <Bar share={ofPeak} color={agentColor(m.agent)} className={figures} />
                </td>
                <td className={cn(TD, tone(metric === "cost"), figures)}>{m.costUsd === null ? <Unpriced /> : formatUsd(m.costUsd)}</td>
                <td className={cn(TD, "hidden text-neutral-400 sm:table-cell", figures)}>{share === null ? "" : formatPercent(share)}</td>
                <td className={cn(TD, LAST, tone(metric === "tokens"), figures)}>{formatTokens(m.processed)}</td>
              </tr>
            );
          })
        )}
      </tbody>
    </table>
  );
};

const PeriodTable: React.FC<{
  view: UsageView;
  resolution: "hour" | "day";
  timeZone: string;
  figures: string;
}> = ({ view, resolution, timeZone, figures }) => (
  <div
    role="region"
    aria-label={resolution === "hour" ? "Usage by hour" : "Usage by day"}
    tabIndex={0}
    className="max-h-[min(30rem,70dvh)] overflow-auto overscroll-x-contain rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-accent"
  >
    <table className="w-full whitespace-nowrap text-left">
      <thead className="sticky top-0 z-[2] bg-neutral-950">
        <HeadRow>
          <th className={cn(TH, FIRST, PINNED)}>{resolution === "hour" ? "Hour" : "Day"}</th>
          {view.agents.map((agent) => (
            <th key={agent} className={TH}>
              <span className="inline-flex items-center gap-1.5">
                <span aria-hidden className="h-2 w-2 rounded-[2px]" style={{ backgroundColor: agentColor(agent) }} />
                {labelForAgent(agent)}
              </span>
            </th>
          ))}
          <th className={TH}>Total cost</th>
          <th className={cn(TH, LAST)}>Tokens</th>
        </HeadRow>
      </thead>
      <tbody>
        {view.periodRows.length === 0 ? (
          <Empty colSpan={view.agents.length + 3} />
        ) : (
          view.periodRows.map((row) => (
            <tr key={row.period} className={cn(ROW, "group")}>
              <td className={cn(TD, FIRST, PINNED, "text-neutral-200 transition-colors duration-150 can-hover:group-hover:bg-neutral-900")}>
                {formatPeriodLong(row.period, resolution, timeZone)}
              </td>
              {view.agents.map((agent) => {
                const cost = row.costByAgent[agent];
                return (
                  <td key={agent} className={cn(TD, "text-right text-neutral-400", figures)}>
                    {cost === undefined ? <span className="text-neutral-600">—</span> : cost === null ? <Unpriced /> : formatUsd(cost)}
                  </td>
                );
              })}
              <td className={cn(TD, "text-right font-medium text-neutral-50", figures)}>
                {row.costUsd === null ? <Unpriced /> : formatUsd(row.costUsd)}
              </td>
              <td className={cn(TD, LAST, "text-right text-neutral-400", figures)}>{formatTokens(row.processed)}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  </div>
);

/** Projects listed before "Show all": the long tail of one-off directories stays a click away. */
const PROJECTS_SHOWN = 12;

const ProjectTable: React.FC<{ view: UsageView; metric: UsageMetric; figures: string }> = ({ view, metric, figures }) => {
  const [showAll, setShowAll] = React.useState(false);
  const projects = showAll ? view.projects : view.projects.slice(0, PROJECTS_SHOWN);
  const hidden = view.projects.length - PROJECTS_SHOWN;
  return (
    <div className="overflow-x-auto">
      <table className="w-full whitespace-nowrap text-left">
        <thead>
          <HeadRow>
            <th className={cn(TH, FIRST, "w-full")}>Project</th>
            <th className={cn(TH, "max-[359px]:hidden")}>Sessions</th>
            <th className={TH}>Cost</th>
            <th className={cn(TH, "hidden sm:table-cell")}>Share</th>
            <th className={cn(TH, LAST)}>Tokens</th>
          </HeadRow>
        </thead>
        <tbody>
          {view.projects.length === 0 ? (
            <Empty colSpan={5} />
          ) : (
            projects.map((p) => (
              <tr key={p.project} className={cn(ROW, "text-right")}>
                <td className={cn(TD, FIRST, "whitespace-normal break-words")}>
                  {p.project === "" ? (
                    <span className="text-neutral-400">Outside workspaces</span>
                  ) : (
                    <>
                      {p.workspace ? <span className="block text-xs text-neutral-500 sm:inline sm:text-ui">{p.workspace} / </span> : null}
                      <span className="font-medium text-neutral-100">{p.name}</span>
                    </>
                  )}
                </td>
                <td className={cn(TD, "text-neutral-400 max-[359px]:hidden", figures)}>{formatCount(p.sessions)}</td>
                <td className={cn(TD, tone(metric === "cost"), figures)}>{p.costUsd === null ? <Unpriced /> : formatUsd(p.costUsd)}</td>
                <td className={cn(TD, "hidden text-neutral-400 sm:table-cell", figures)}>{p.share === null ? "" : formatPercent(p.share)}</td>
                <td className={cn(TD, LAST, tone(metric === "tokens"), figures)}>{formatTokens(p.processed)}</td>
              </tr>
            ))
          )}
        </tbody>
      </table>
      {hidden > 0 ? (
        <button
          type="button"
          onClick={() => setShowAll((v) => !v)}
          aria-expanded={showAll}
          className="mt-1 h-8 rounded-md px-2 text-xs font-medium text-neutral-400 transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:h-10"
        >
          {showAll ? "Show fewer" : `Show all ${formatCount(view.projects.length)} projects`}
        </button>
      ) : null}
    </div>
  );
};
