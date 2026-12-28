/**
 * A workflow's runs (the runs list), newest first and grouped by day:
 * what started each one, how it went — a failure says why, a live run says
 * where it is, one that waits says it needs the user — and when and how long.
 * A flask marks test runs. Status filters over the loaded runs; "Load more"
 * pages back with the `before` cursor.
 *
 * The Runs mode supplies the rows, paging state and shared clock. A run that
 * arrives pushes the others down instead of jumping them. On a phone
 * (`variant="sheet"`) every row and filter is ≥ 40 px.
 */

import React, { useMemo } from "react";
import { FlaskConical, Loader2 } from "lucide-react";

import type { WorkflowRunSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { relativeTime } from "../../../lib/relative-time";
import { formatDuration, runElapsedMs } from "../../../lib/workflows/format";
import { runGateBadge } from "../../../lib/workflows/gates";
import {
  filterRuns,
  formatClock,
  formatStepDuration,
  RUN_STATUS_FILTERS,
  runFilterCounts,
  runOutcomeText,
  runStatusView,
  type RunStatusFilter
} from "../../../lib/workflows/run-view";
import { RailNotice } from "../../right-rail/primitives";
import { useFlipList } from "../../sidebar/use-flip-list";
import { Button } from "../../ui/button";
import { Glide } from "../../ui/glide";
import { SkeletonRows } from "../../ui/skeleton";
import { FOCUS_RING, startedByText, StatusGlyph, type RunsVariant } from "./shared";

export interface RunsListProps {
  runs: readonly WorkflowRunSummary[];
  selectedRunId: string | null;
  onSelect: (runId: string) => void;
  filter: RunStatusFilter;
  onFilterChange: (filter: RunStatusFilter) => void;
  /** The clock relative times and live durations read. */
  now: number;
  variant?: RunsVariant;
  /** The first page is on its way. */
  loading?: boolean;
  /** The first page failed. */
  error?: string | null;
  onRetry?: () => void;
  hasMore?: boolean;
  loadingMore?: boolean;
  moreError?: string | null;
  onLoadMore?: () => void;
  className?: string;
}

const dayStart = (time: number): number => new Date(time).setHours(0, 0, 0, 0);

/** The day a run started on, as a heading: "Today", "Yesterday", "Mon, Dec 14". */
function dayLabel(run: WorkflowRunSummary, now: number): string {
  const time = Date.parse(run.startedAt ?? run.queuedAt);
  if (Number.isNaN(time)) return "Earlier";
  const days = Math.round((dayStart(now) - dayStart(time)) / 86_400_000);
  if (days <= 0) return "Today";
  if (days === 1) return "Yesterday";
  return new Date(time).toLocaleDateString("en-US", { weekday: "short", month: "short", day: "numeric" });
}

export const RunsList: React.FC<RunsListProps> = ({
  runs,
  selectedRunId,
  onSelect,
  filter,
  onFilterChange,
  now,
  variant = "docked",
  loading = false,
  error = null,
  onRetry,
  hasMore = false,
  loadingMore = false,
  moreError = null,
  onLoadMore,
  className
}) => {
  const sheet = variant === "sheet";
  const counts = useMemo(() => runFilterCounts(runs), [runs]);
  const shown = useMemo(() => filterRuns(runs, filter), [runs, filter]);
  const list = useFlipList<HTMLUListElement>();
  // Only filters with something behind them; none at all while every run ended the same way.
  const filters = RUN_STATUS_FILTERS.filter(
    (option) => option.id === "all" || option.id === filter || counts[option.id] > 0
  );
  const showFilters = filters.length > 2 || filter !== "all";

  let day = "";
  const rows: React.ReactNode[] = [];
  for (const run of shown) {
    const label = dayLabel(run, now);
    if (label !== day) {
      // One day of runs needs no heading while it is today.
      if (day !== "" || label !== "Today") {
        rows.push(
          <li key={`day:${label}`} data-flip={`day:${label}`} className="px-2 pb-1 pt-3 text-xs font-medium text-neutral-400 first:pt-1">
            {label}
          </li>
        );
      }
      day = label;
    }
    rows.push(
      <RunRow
        key={run.id}
        run={run}
        now={now}
        today={label === "Today"}
        sheet={sheet}
        selected={run.id === selectedRunId}
        onSelect={onSelect}
      />
    );
  }

  return (
    <section aria-label="Runs" className={cn("flex min-h-0 flex-col", className)}>
      {showFilters ? (
        <div
          role="group"
          aria-label="Filter runs by status"
          // Docked they wrap (a cut-off one reads as a bug); on a phone they scroll sideways in one row.
          className={cn(
            "shrink-0 pb-2",
            sheet ? "overflow-x-auto overscroll-x-contain px-3 [scrollbar-width:none] [&::-webkit-scrollbar]:hidden" : "px-2"
          )}
        >
          <div className={cn("relative flex gap-0.5", sheet ? "w-max" : "flex-wrap")}>
            <Glide active={filter} />
            {filters.map((option) => {
              const active = option.id === filter;
              return (
                <button
                  key={option.id}
                  type="button"
                  aria-pressed={active}
                  data-glide={active ? "" : undefined}
                  onClick={() => onFilterChange(option.id)}
                  className={cn(
                    "relative inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md font-medium transition-colors duration-150",
                    FOCUS_RING,
                    sheet ? "h-10 px-3 text-ui" : "h-7 px-2 text-xs coarse:h-10 coarse:px-3",
                    active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
                  )}
                >
                  {option.label}
                  <span className="font-normal tabular-nums text-neutral-500">{counts[option.id]}</span>
                </button>
              );
            })}
          </div>
        </div>
      ) : null}

      <div className={cn("min-h-0 flex-1 overflow-y-auto overscroll-contain", sheet ? "px-2" : "px-1.5")}>
        {shown.length > 0 ? (
          <ul ref={list} className="relative space-y-px">
            {rows}
          </ul>
        ) : loading ? (
          <SkeletonRows rows={5} label="Loading runs" />
        ) : error ? (
          <RailNotice {...(onRetry ? { onRetry } : {})}>{error}</RailNotice>
        ) : (
          <p className="px-2 py-3 text-xs text-neutral-400">
            {runs.length === 0 ? "No runs yet. Run now starts one." : "No loaded run matches this filter."}
          </p>
        )}

        {hasMore || moreError ? (
          <div className="py-2">
            {moreError ? <p className="px-2 pb-1.5 text-xs text-danger [overflow-wrap:anywhere]">{moreError}</p> : null}
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={onLoadMore}
              disabled={loadingMore || !onLoadMore}
              className={cn("w-full", sheet && "h-10")}
            >
              {loadingMore ? <Loader2 size={13} aria-hidden className="motion-safe:animate-spin" /> : null}
              {loadingMore ? "Loading older runs…" : moreError ? "Try again" : "Load more"}
            </Button>
          </div>
        ) : null}
      </div>
    </section>
  );
};

/** The row's second line: why it failed, where it is, what it waits for — else how it ended. */
function runNote(run: WorkflowRunSummary, now: number): { text: string; className: string } {
  const gate = runGateBadge(run);
  if (gate) {
    const where = run.current?.name ? ` · ${run.current.name}` : "";
    return { text: `${gate.text}${where}`, className: gate.tone === "warn" ? "text-warn" : "text-neutral-300" };
  }
  if (run.status === "running") {
    const current = run.current;
    if (!current || current.total <= 0) return { text: "Starting", className: "text-neutral-300" };
    const step = Math.min(Math.max(current.index, 1), current.total);
    return { text: [`Step ${step}/${current.total}`, current.name].filter(Boolean).join(" · "), className: "text-neutral-300" };
  }
  const label = runStatusView(run).label;
  if (run.status === "failed" || run.status === "interrupted") {
    return { text: run.error?.trim() || label, className: "text-danger" };
  }
  // Held back or skipped: why it did not start.
  if (run.status === "skipped" || run.skipDetail !== undefined) return { text: runOutcomeText(run, now), className: "text-neutral-500" };
  return { text: label, className: "text-neutral-500" };
}

const RunRow: React.FC<{
  run: WorkflowRunSummary;
  now: number;
  /** Under "Today", when is a distance; under a date, a clock time. */
  today: boolean;
  sheet: boolean;
  selected: boolean;
  onSelect: (runId: string) => void;
}> = ({ run, now, today, sheet, selected, onSelect }) => {
  const view = runStatusView(run);
  const skipped = run.status === "skipped";
  const note = runNote(run, now);
  const elapsed = skipped ? null : runElapsedMs(run, now);
  const at = run.startedAt ?? run.queuedAt;
  const when = today ? relativeTime(at, now) : (formatClock(at, now).split(" ").at(-1) ?? "");
  return (
    <li data-flip={run.id}>
      <button
        type="button"
        aria-current={selected ? "true" : undefined}
        onClick={() => onSelect(run.id)}
        title={runOutcomeText(run, now)}
        className={cn(
          "flex w-full min-w-0 items-start gap-2.5 rounded-md px-2 text-left transition-colors duration-150",
          FOCUS_RING,
          "focus-visible:ring-inset",
          sheet ? "min-h-14 py-2.5" : "py-1.5 coarse:min-h-12 coarse:py-2",
          selected ? "bg-neutral-800" : "can-hover:hover:bg-neutral-800/50 active:bg-neutral-800/70"
        )}
      >
        <span className="flex h-5 shrink-0 items-center">
          <StatusGlyph icon={view.icon} size={14} asks={(run.pendingPersonGates ?? 0) > 0} />
        </span>
        <span className="sr-only">{view.label}:</span>
        <span className="min-w-0 flex-1">
          <span className="flex min-w-0 items-center gap-1.5">
            <span
              className={cn(
                "truncate text-ui font-medium",
                selected ? "text-neutral-50" : skipped ? "text-neutral-400" : "text-neutral-200"
              )}
            >
              {startedByText(run)}
            </span>
            {run.test ? <FlaskConical size={12} aria-label="Test run" className="shrink-0 text-neutral-400" /> : null}
          </span>
          <span className={cn("block truncate text-xs", note.className)}>{note.text}</span>
        </span>
        <span className="shrink-0 whitespace-nowrap text-right text-xs tabular-nums text-neutral-500">
          <span className="block leading-5">{when}</span>
          {elapsed !== null ? (
            <span className={cn("block", view.live && "text-neutral-300")}>
              {elapsed < 60_000 ? formatStepDuration(elapsed) : formatDuration(elapsed)}
            </span>
          ) : null}
        </span>
      </button>
    </li>
  );
};
