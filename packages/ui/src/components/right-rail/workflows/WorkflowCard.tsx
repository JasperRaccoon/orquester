/**
 * One workflow in the rail, as a row: how its last run stands (or that it runs
 * now, or waits for the user), its name and enabled switch, when it runs — and
 * a third line only when there is something to say: the step in progress, why
 * the last run failed, a decision to make, a problem to fix. Opened, it shows
 * the rest: every trigger, Run now / Edit / more, and its last runs; a run
 * opens the editor on it.
 *
 * Presentational: everything arrives as props (the clock too), so a static
 * render check draws every state without a store. Every control is a real
 * button with a visible label or an accessible name, and on a phone
 * (`variant="sheet"`) every target is at least 40 px. Run now and Edit show on
 * the closed row under a mouse; both are always in the open one.
 */

import React from "react";
import { AlertCircle, AlertTriangle, Clock, Copy, GitBranch, Hand, Loader2, MoreHorizontal, Pencil, Play, Trash2 } from "lucide-react";

import type { WorkflowRunSummary, WorkflowSummary, WorkflowTriggerSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import {
  formatAgo,
  formatDuration,
  liveRunOf,
  runElapsedMs,
  runProgress,
  runStatusLabel,
  triggerLine
} from "../../../lib/workflows/format";
import { runStatusView } from "../../../lib/workflows/run-view";
import type { WorkflowRunsList } from "../../../lib/workflows/store";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { Button } from "../../ui/button";
import { DropdownItem, DropdownSeparator } from "../../ui/dropdown";
import { IconButton } from "../../ui/icon-button";
import { SkeletonRows } from "../../ui/skeleton";
import { startedByText, StatusGlyph } from "../../workflows/runs/shared";
import { Popover } from "../../workflows/ui/Popover";
import { RailNotice, RailSectionLabel, RailSwitch, RailUnfold, railCardClass } from "../primitives";

export interface WorkflowCardProps {
  workflow: WorkflowSummary;
  variant: "docked" | "sheet";
  /** The clock every relative time and live duration reads. */
  now: number;
  expanded: boolean;
  /** The open row's last runs (ignored while collapsed). */
  runs: WorkflowRunsList | null;
  /** A Run now is on its way. */
  starting: boolean;
  /** Why Edit / opening a run cannot work here (no project open), else `null`. */
  editDisabledReason: string | null;
  onToggleExpanded: () => void;
  onToggleEnabled: (enabled: boolean) => void;
  onRun: () => void;
  onEdit: () => void;
  onOpenRun: (runId: string) => void;
  onDuplicate: () => void;
  onDelete: () => void;
  onRetryRuns: () => void;
  /** Its runs' decisions waiting on the user (spec 2026-11-10 §6.4), under the row. */
  gates?: React.ReactNode;
}

const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/** How many of its last runs the open row lists before "All runs". */
const RUNS_SHOWN = 6;

function TriggerIcon({ trigger }: { trigger: WorkflowTriggerSummary }): React.ReactElement {
  const Icon = trigger.type === "trigger.schedule" ? Clock : trigger.type === "trigger.git" ? GitBranch : Hand;
  return <Icon size={12} aria-hidden className="mt-1 shrink-0 text-neutral-500" />;
}

/** The trigger's own words; the daemon may end them with its next firing, which the row says its own way. */
function triggerWords(trigger: WorkflowTriggerSummary, now: number): string {
  return triggerLine({ ...trigger, nextRunAt: null }, now).replace(/ · next .*$/, "");
}

/** "in 12m", "in 21h", "in 3d": how far off the next run is. */
function untilText(iso: string | null | undefined, now: number): string {
  const time = iso ? Date.parse(iso) : Number.NaN;
  if (Number.isNaN(time)) return "";
  const minutes = Math.floor((time - now) / 60_000);
  if (minutes < 1) return time <= now ? "due" : "in <1m";
  if (minutes < 60) return `in ${minutes}m`;
  return minutes < 48 * 60 ? `in ${Math.floor(minutes / 60)}h` : `in ${Math.floor(minutes / 1_440)}d`;
}

/** The thin line under the step in progress; indeterminate while nothing is known. */
const ProgressBar: React.FC<{ fraction: number | null; label: string }> = ({ fraction, label }) => (
  <div
    role="progressbar"
    aria-label={label}
    aria-valuemin={fraction === null ? undefined : 0}
    aria-valuemax={fraction === null ? undefined : 100}
    aria-valuenow={fraction === null ? undefined : Math.round(fraction * 100)}
    className="h-0.5 overflow-hidden rounded-full bg-neutral-800"
  >
    <div
      className={cn(
        "h-full rounded-full bg-accent transition-[width] duration-500 ease-out-expo motion-reduce:transition-none",
        fraction === null && "w-1/3 opacity-60 motion-safe:animate-pulse"
      )}
      style={fraction === null ? undefined : { width: `${Math.max(4, Math.round(fraction * 100))}%` }}
    />
  </div>
);

export const WorkflowCard: React.FC<WorkflowCardProps> = (props) => {
  const { workflow, variant, now, expanded, editDisabledReason } = props;
  const sheet = variant === "sheet";
  const live = liveRunOf(workflow);
  const progress = live ? runProgress(live, now) : null;
  const extraRuns = Math.max(0, workflow.activeRuns.length - 1);
  const asks = workflow.activeRuns.some((run) => (run.pendingPersonGates ?? 0) > 0);
  const last = live ? null : workflow.lastRun;
  const status = last ? runStatusView(last) : live ? runStatusView(live) : null;
  const failure = last && (last.status === "failed" || last.status === "interrupted") ? last : null;
  const triggerError = workflow.triggers.find((trigger) => trigger.lastError)?.lastError ?? null;
  const ago = last ? formatAgo(last.endedAt ?? last.startedAt ?? last.queuedAt, now) : "";
  const liveMs = live ? runElapsedMs(live, now) : null;

  // The trigger that fires first stands for them all on the row.
  const next = workflow.enabled
    ? [...workflow.triggers].filter((trigger) => trigger.nextRunAt).sort((a, b) => Date.parse(a.nextRunAt!) - Date.parse(b.nextRunAt!))[0]
    : undefined;
  const lead = next ?? workflow.triggers[0];
  const until = next ? untilText(next.nextRunAt, now) : "";
  const more = workflow.triggers.length - 1;
  const schedule = lead && lead.type !== "trigger.manual" ? triggerWords(lead, now) : "When you press Run";

  // Open from the start (the panel came back): no unfolding.
  const openAtMount = React.useRef(expanded);
  if (!expanded) openAtMount.current = false;

  const run = (): void => {
    if (!props.starting) props.onRun();
  };
  const runIcon = props.starting ? (
    <Loader2 size={13} aria-hidden className="motion-safe:animate-spin" />
  ) : (
    <Play size={12} aria-hidden className="fill-current" />
  );
  const actionClass = cn("whitespace-nowrap", sheet && "h-10 flex-1");
  const when = live ? (liveMs === null ? "" : formatDuration(liveMs)) : ago;

  return (
    <article data-workflow-card={workflow.id} aria-label={workflow.name} className={cn(railCardClass(expanded), "group/card")}>
      <div className={cn("relative flex items-start gap-2.5 px-2.5", sheet ? "py-2.5" : "py-1.5")}>
        <span className="flex h-5 w-4 shrink-0 items-center justify-center" title={status?.label ?? "Never run"}>
          <StatusGlyph icon={status?.icon ?? "pending"} size={14} asks={asks} />
          <span className="sr-only">{asks ? "Needs your decision" : (status?.label ?? "Never run")}</span>
        </span>

        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-start gap-2">
            {/* The whole row opens it: the button's hit area covers the row, under its other controls. */}
            <button
              type="button"
              aria-expanded={expanded}
              title={expanded ? undefined : workflow.description ? `${workflow.name}\n${workflow.description}` : workflow.name}
              onClick={props.onToggleExpanded}
              className={cn(
                "min-w-0 flex-1 rounded text-left text-ui font-medium leading-5 after:absolute after:inset-0 after:content-['']",
                expanded ? "[overflow-wrap:anywhere]" : "truncate",
                workflow.enabled || live ? "text-neutral-100" : "text-neutral-400",
                "focus:outline-none focus-visible:after:rounded-lg focus-visible:after:ring-2 focus-visible:after:ring-accent"
              )}
            >
              {workflow.name}
            </button>
            {sheet && !expanded ? (
              <IconButton
                label={`Run ${workflow.name} now`}
                title=""
                aria-busy={props.starting ? true : undefined}
                onClick={run}
                className="relative z-10 -my-2.5 h-10 w-10"
              >
                {runIcon}
              </IconButton>
            ) : null}
            <RailSwitch
              checked={workflow.enabled}
              sheet={sheet}
              label={`Enable ${workflow.name}`}
              title={workflow.enabled ? "On: its triggers start it" : "Off: it runs only from Run now, or when another workflow calls it"}
              onChange={props.onToggleEnabled}
              className={cn("relative z-10 -mr-1", sheet ? "-my-2.5" : "-my-1 coarse:-my-2.5")}
            />
          </div>

          <div className="flex h-5 min-w-0 items-center gap-2 text-xs text-neutral-400">
            <span
              className={cn("min-w-0 flex-1 truncate tabular-nums", !workflow.enabled && "text-neutral-500")}
              title={workflow.triggers.map((trigger) => triggerLine(trigger, now)).join("\n") || undefined}
            >
              {schedule}
              {until ? <span className="text-neutral-300"> · {until}</span> : null}
              {more > 0 ? ` · +${more}` : ""}
            </span>
            {/* One cell: when it last ran, giving way to its actions under a mouse. */}
            <span className="relative flex h-5 shrink-0 items-center justify-end">
              <span
                className={cn(
                  "tabular-nums text-neutral-500 transition-opacity duration-150",
                  !sheet && !expanded && "can-hover:group-hover/card:opacity-0 can-hover:group-focus-within/card:opacity-0"
                )}
              >
                {when}
              </span>
              {!sheet && !expanded ? (
                <span
                  className={cn(
                    "absolute right-0 top-1/2 z-10 hidden -translate-y-1/2 items-center gap-0.5 rounded-md bg-neutral-800 opacity-0 transition-opacity duration-150 can-hover:flex",
                    "can-hover:pointer-events-none can-hover:group-hover/card:pointer-events-auto can-hover:group-hover/card:opacity-100",
                    "can-hover:group-focus-within/card:pointer-events-auto can-hover:group-focus-within/card:opacity-100"
                  )}
                >
                  <IconButton label="Run now" aria-busy={props.starting ? true : undefined} onClick={run} className="h-6 w-6">
                    {runIcon}
                    <span className="sr-only">Run now</span>
                  </IconButton>
                  <IconButton
                    label="Edit"
                    title={editDisabledReason ?? "Open the editor"}
                    disabled={editDisabledReason !== null}
                    onClick={props.onEdit}
                    className="h-6 w-6"
                  >
                    <Pencil size={12} aria-hidden />
                    <span className="sr-only">Edit</span>
                  </IconButton>
                </span>
              ) : null}
            </span>
          </div>

          {live && progress && !asks ? (
            <div className="mt-0.5 space-y-1.5">
              <p className="flex min-w-0 items-baseline gap-2 text-xs text-neutral-200">
                <span className="min-w-0 flex-1 truncate">{live.current?.name ?? (live.status === "queued" ? "Queued" : "Starting")}</span>
                <span className="shrink-0 tabular-nums text-neutral-400">
                  {live.test ? "Test · " : ""}
                  {live.current && live.current.total > 0 ? `${Math.min(live.current.index, live.current.total)} of ${live.current.total}` : ""}
                  {extraRuns > 0 ? ` · +${extraRuns} more` : ""}
                </span>
              </p>
              <ProgressBar fraction={progress.fraction} label={`${workflow.name} progress`} />
            </div>
          ) : null}
          {failure ? (
            <button
              type="button"
              disabled={editDisabledReason !== null}
              title={editDisabledReason ?? failure.error ?? "Open the failed run"}
              onClick={() => props.onOpenRun(failure.id)}
              className={cn(
                "relative z-10 block w-full rounded text-left text-xs text-danger underline-offset-2 can-hover:enabled:hover:underline",
                FOCUS_RING,
                sheet ? "-my-1.5 min-h-10" : "coarse:-my-1.5 coarse:min-h-10"
              )}
            >
              <span className="line-clamp-2 [overflow-wrap:anywhere]">{failure.error?.trim() || runStatusLabel(failure)}</span>
              <span className="sr-only">. Open the run</span>
            </button>
          ) : null}
          {triggerError ? (
            <p className="mt-0.5 flex items-start gap-1.5 text-xs text-warn">
              <AlertTriangle size={12} aria-hidden className="mt-0.5 shrink-0" />
              <span className="line-clamp-2 min-w-0 [overflow-wrap:anywhere]">{triggerError}</span>
            </p>
          ) : null}
          {workflow.errorCount > 0 ? (
            <ProblemsChip workflow={workflow} sheet={sheet} editDisabledReason={editDisabledReason} onEdit={props.onEdit} />
          ) : null}
        </div>
      </div>

      {props.gates ? <div className={cn("pb-1.5 empty:hidden", sheet ? "px-2" : "pl-9 pr-2.5")}>{props.gates}</div> : null}

      {expanded ? (
        <RailUnfold animate={!openAtMount.current}>
          <div className="space-y-3 px-2.5 pb-2.5">
            {workflow.description || workflow.triggers.length > 1 ? (
              <div className="space-y-1.5 pl-[1.625rem] text-xs text-neutral-400">
                {workflow.description ? <p className="text-pretty [overflow-wrap:anywhere]">{workflow.description}</p> : null}
                {workflow.triggers.length > 1 ? (
                  <ul className="space-y-0.5">
                    {workflow.triggers.map((trigger) => {
                      const nextIn = workflow.enabled ? untilText(trigger.nextRunAt, now) : "";
                      return (
                        <li key={trigger.nodeId} className="flex min-w-0 items-start gap-1.5" title={triggerLine(trigger, now)}>
                          <TriggerIcon trigger={trigger} />
                          <span className="min-w-0 tabular-nums [overflow-wrap:anywhere]">
                            {triggerWords(trigger, now)}
                            {nextIn ? <span className="text-neutral-300"> · {nextIn}</span> : null}
                          </span>
                        </li>
                      );
                    })}
                  </ul>
                ) : null}
              </div>
            ) : null}

            <div className="flex items-center gap-1.5">
              <Button
                type="button"
                size="sm"
                variant="secondary"
                aria-busy={props.starting ? true : undefined}
                onClick={run}
                className={cn(actionClass, props.starting && "opacity-70")}
              >
                {runIcon}
                Run now
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={editDisabledReason !== null}
                title={editDisabledReason ?? "Open the editor"}
                onClick={props.onEdit}
                className={actionClass}
              >
                <Pencil size={12} aria-hidden />
                Edit
              </Button>
              {sheet ? null : <span className="flex-1" />}
              <AdaptiveMenu
                align="right"
                width="w-44"
                title={workflow.name}
                focusOnOpen
                trigger={
                  <span
                    title="More actions"
                    className={cn(
                      "inline-flex items-center justify-center rounded-md text-neutral-400 transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
                      sheet ? "h-10 w-10" : "h-7 w-7 coarse:h-10 coarse:w-10"
                    )}
                  >
                    <MoreHorizontal size={15} aria-hidden />
                    <span className="sr-only">More actions for {workflow.name}</span>
                  </span>
                }
              >
                <DropdownItem icon={<Copy size={14} />} onClick={props.onDuplicate}>
                  Duplicate
                </DropdownItem>
                <DropdownSeparator />
                <DropdownItem
                  icon={<Trash2 size={14} />}
                  onClick={props.onDelete}
                  className="text-danger can-hover:hover:bg-danger-500/10 can-hover:hover:text-danger"
                >
                  Delete
                </DropdownItem>
              </AdaptiveMenu>
            </div>

            <RecentRuns
              list={props.runs}
              now={now}
              sheet={sheet}
              disabledReason={editDisabledReason}
              onOpenRun={props.onOpenRun}
              onRetry={props.onRetryRuns}
            />
          </div>
        </RailUnfold>
      ) : null}
    </article>
  );
};

/** "1 problem" / "N problems". */
function problemCountText(count: number): string {
  return count === 1 ? "1 problem" : `${count} problems`;
}

/**
 * What the problems chip says on hover (its `title`) and to a screen reader:
 * each known problem on its own line, then what is left out — or, from a
 * daemon that sends the count alone, the count.
 */
function problemsHoverText(workflow: Pick<WorkflowSummary, "errorCount" | "errors" | "errorsOmitted">): string {
  const errors = workflow.errors ?? [];
  if (errors.length === 0) return `${problemCountText(workflow.errorCount)} — open the editor to see and fix them before enabling it.`;
  const more = Math.max(workflow.errorsOmitted ?? 0, workflow.errorCount - errors.length);
  return [...errors.map((problem) => problem.message), ...(more > 0 ? [`+${more} more`] : [])].join("\n");
}

/**
 * The problems chip: hover shows what they are (`title`); a click, tap or
 * Enter opens a small popover listing each one, with the way into the editor.
 * Opening moves focus into it ("Open the editor", else the list); Esc closes
 * it (the Popover's own), and focus comes back to the chip.
 */
const ProblemsChip: React.FC<{
  workflow: WorkflowSummary;
  sheet: boolean;
  editDisabledReason: string | null;
  onEdit: () => void;
  className?: string;
}> = ({ workflow, sheet, editDisabledReason, onEdit, className }) => {
  const [open, setOpen] = React.useState(false);
  const chipRef = React.useRef<HTMLButtonElement | null>(null);
  const editRef = React.useRef<HTMLButtonElement | null>(null);
  const listRef = React.useRef<HTMLDivElement | null>(null);
  const closeReason = React.useRef<"dismiss" | "edit">("dismiss");
  const wasOpen = React.useRef(false);
  const close = React.useCallback((reason: "dismiss" | "edit") => {
    closeReason.current = reason;
    setOpen(false);
  }, []);
  React.useEffect(() => {
    if (open) {
      wasOpen.current = true;
      // The panel is placed (and made visible) in a frame of its own; focus once it shows.
      const frame = requestAnimationFrame(() => {
        const target = editRef.current && !editRef.current.disabled ? editRef.current : listRef.current;
        target?.focus();
      });
      return () => cancelAnimationFrame(frame);
    }
    if (!wasOpen.current) return;
    wasOpen.current = false;
    const active = document.activeElement;
    if (closeReason.current === "dismiss" && (active === null || active === document.body)) chipRef.current?.focus();
    closeReason.current = "dismiss";
    return undefined;
  }, [open]);
  const errors = workflow.errors ?? [];
  const more = Math.max(workflow.errorsOmitted ?? 0, workflow.errorCount - errors.length);
  const count = problemCountText(workflow.errorCount);
  return (
    <>
      <button
        ref={chipRef}
        type="button"
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={`${count} in ${workflow.name} — show them`}
        title={problemsHoverText(workflow)}
        onClick={() => (open ? close("dismiss") : setOpen(true))}
        className={cn(
          "relative z-10 -ml-1 inline-flex max-w-full items-center gap-1.5 truncate rounded-md px-1 text-xs leading-5 text-danger",
          "transition-colors duration-150 can-hover:hover:bg-danger-soft/40",
          FOCUS_RING,
          sheet ? "-my-1.5 min-h-10" : "coarse:-my-1.5 coarse:min-h-10",
          className
        )}
      >
        <AlertCircle size={12} aria-hidden className="shrink-0" />
        {count} to fix
      </button>
      <Popover
        open={open}
        anchor={{ element: chipRef.current }}
        onClose={() => close("dismiss")}
        ignoreOutside={(target) => chipRef.current?.contains(target) ?? false}
        align="end"
        ariaLabel={`Problems in ${workflow.name}`}
        className="w-[300px] max-w-[calc(100vw-16px)]"
      >
        <div className="px-3 pb-1 pt-2.5">
          <div className="text-ui font-medium text-neutral-100">{count}</div>
          <p className="text-xs text-neutral-400">Fix {workflow.errorCount === 1 ? "it" : "them"} in the editor to enable this workflow.</p>
        </div>
        <div ref={listRef} tabIndex={-1} className="min-h-0 flex-1 overflow-y-auto px-3 py-1.5 focus:outline-none">
          {errors.length === 0 ? (
            <p className="py-1 text-xs text-neutral-400">
              The editor lists {workflow.errorCount === 1 ? "it" : "them"} and marks each block in red.
            </p>
          ) : (
            <ul className="space-y-1">
              {errors.map((problem, index) => (
                <li
                  key={`${problem.code}:${problem.nodeId ?? ""}:${problem.field ?? ""}:${index}`}
                  className="flex items-start gap-2 py-1 text-xs text-neutral-200"
                >
                  <AlertCircle size={13} aria-hidden className="mt-0.5 shrink-0 text-danger" />
                  <span className="min-w-0 break-words">{problem.message}</span>
                </li>
              ))}
              {more > 0 ? <li className="pl-[21px] text-xs text-neutral-400">+{more} more in the editor</li> : null}
            </ul>
          )}
        </div>
        <div className="p-2">
          <Button
            ref={editRef}
            type="button"
            size="sm"
            variant="secondary"
            disabled={editDisabledReason !== null}
            title={editDisabledReason ?? "Open the editor"}
            onClick={() => {
              close("edit");
              onEdit();
            }}
            className={cn("w-full", sheet ? "h-10" : "h-7 coarse:h-10")}
          >
            <Pencil size={12} aria-hidden />
            Open the editor
          </Button>
        </div>
      </Popover>
    </>
  );
};

/** The open row's last runs: how each ended, what started it, when and how long. */
const RecentRuns: React.FC<{
  list: WorkflowRunsList | null;
  now: number;
  sheet: boolean;
  disabledReason: string | null;
  onOpenRun: (runId: string) => void;
  onRetry: () => void;
}> = ({ list, now, sheet, disabledReason, onOpenRun, onRetry }) => {
  const runs = list?.runs ?? [];
  const loading = !list || list.status === "idle" || list.status === "loading";
  return (
    <div>
      <RailSectionLabel className="pb-1">Recent runs</RailSectionLabel>
      {runs.length === 0 ? (
        loading ? (
          <SkeletonRows rows={2} label="Loading the runs" />
        ) : list?.status === "error" ? (
          <RailNotice onRetry={onRetry}>{list.error}</RailNotice>
        ) : (
          <p className="px-0.5 text-xs text-neutral-400">None yet. Run now starts the first.</p>
        )
      ) : (
        <ul className="-mx-1">
          {runs.slice(0, RUNS_SHOWN).map((run) => (
            <RecentRun key={run.id} run={run} now={now} sheet={sheet} disabledReason={disabledReason} onOpen={() => onOpenRun(run.id)} />
          ))}
        </ul>
      )}
      {runs.length > RUNS_SHOWN ? (
        <Button
          type="button"
          size="sm"
          variant="ghost"
          disabled={disabledReason !== null}
          title={disabledReason ?? "Every run, in the editor"}
          onClick={() => onOpenRun(runs[0]!.id)}
          className={cn("-ml-1 px-1.5 text-neutral-400", sheet && "h-10")}
        >
          All runs
        </Button>
      ) : null}
    </div>
  );
};

const RecentRun: React.FC<{ run: WorkflowRunSummary; now: number; sheet: boolean; disabledReason: string | null; onOpen: () => void }> = ({
  run,
  now,
  sheet,
  disabledReason,
  onOpen
}) => {
  const elapsed = runElapsedMs(run, now);
  const asks = (run.pendingPersonGates ?? 0) > 0;
  return (
    <li>
      <button
        type="button"
        disabled={disabledReason !== null}
        title={disabledReason ?? `Open this run (${runStatusLabel(run)})`}
        onClick={onOpen}
        className={cn(
          "flex w-full min-w-0 items-center gap-2 rounded-md px-1.5 text-left text-xs transition-colors duration-150 can-hover:enabled:hover:bg-neutral-800/70 active:bg-neutral-800",
          "disabled:cursor-not-allowed",
          FOCUS_RING,
          sheet ? "min-h-10" : "min-h-7 coarse:min-h-10"
        )}
      >
        <span className="flex w-3.5 shrink-0 justify-center">
          <StatusGlyph icon={runStatusView(run).icon} size={13} asks={asks} />
        </span>
        <span className="sr-only">{runStatusLabel(run)}:</span>
        <span className="min-w-0 flex-1 truncate text-neutral-300">
          {asks ? "Needs you" : startedByText(run)}
          {run.test ? <span className="text-neutral-500"> · test</span> : null}
        </span>
        <span className="shrink-0 tabular-nums text-neutral-400">{formatAgo(run.startedAt ?? run.queuedAt, now)}</span>
        <span className="w-12 shrink-0 text-right tabular-nums text-neutral-500">{elapsed === null ? "" : formatDuration(elapsed)}</span>
      </button>
    </li>
  );
};
