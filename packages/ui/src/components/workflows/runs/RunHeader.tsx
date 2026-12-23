/**
 * The head of a run's view (spec §7.3): how it stands in one line — "Failed at
 * Audit", "Running Backfill", "Waiting for your decision" — the cause under it
 * when it failed, what started it, when and for how long (live while it runs),
 * the project it ran in — a temporary one's fate, with "Delete temp project
 * now" — and the run's actions: Decide, Retry from failed block, Retry run,
 * Cancel run.
 *
 * The actions arrive as a `RunActionsState` (`useRunActions`). Whether the run counts as viewed is
 * the Runs mode's call (`useRunOnScreen`), not this component's: only a
 * finished run, shown, in a visible document.
 */

import React, { useState } from "react";
import { Ban, FolderGit2, FolderX, Loader2, RotateCcw, StepForward, Trash2 } from "lucide-react";

import type { WorkflowBlockRun, WorkflowRunSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { runElapsedMs } from "../../../lib/workflows/format";
import { failedBlocksOf, formatClock, formatStepDuration, runActions, runStatusView } from "../../../lib/workflows/run-view";
import { RailNotice } from "../../right-rail/primitives";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { ConfirmDialog } from "../../ui/confirm-dialog";
import type { RunActionsState } from "./use-run-actions";
import { FOCUS_RING, startedByText, StatusGlyph, type RunsVariant } from "./shared";

export interface RunHeaderProps {
  run: WorkflowRunSummary;
  /** The run's live block states (for "Retry from failed block"). */
  blocks: Readonly<Record<string, WorkflowBlockRun>>;
  now: number;
  actions: RunActionsState;
  variant?: RunsVariant;
  /** Name the workflow in the title (a view outside its editor tab). */
  showWorkflowName?: boolean;
  /** Take the user to the decision the run waits on; omitted while it is already on screen. */
  onDecide?: () => void;
  /** The decision itself, where it is the first thing to do (a phone): above the other actions. */
  decision?: React.ReactNode;
  /** At the end of the actions row (the Steps / Canvas switch). */
  aside?: React.ReactNode;
  /** Open another run (the one this retried, the parent of a sub-workflow run). */
  onOpenRun?: (runId: string) => void;
  className?: string;
}

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) ?? path;
}

/** How the run stands, in one line, and why when it failed. */
function headline(run: WorkflowRunSummary, blocks: Readonly<Record<string, WorkflowBlockRun>>): { title: string; cause: string | null } {
  const { label } = runStatusView(run);
  if ((run.pendingPersonGates ?? 0) > 0) return { title: "Waiting for your decision", cause: null };
  if (run.status === "running") return { title: run.current?.name ? `Running ${run.current.name}` : label, cause: null };
  if (run.status === "queued" || run.status === "skipped") return { title: label, cause: run.skipDetail ?? null };
  const error = run.error?.trim() || null;
  const failed = failedBlocksOf(blocks).find((block) => block.status === "failed");
  if (run.status !== "failed" || !failed) return { title: label, cause: error };
  // The run's error starts with the block's name; the title has it already.
  const prefix = `${failed.name}: `;
  return { title: `Failed at ${failed.name}`, cause: error?.startsWith(prefix) ? error.slice(prefix.length) : error };
}

export const RunHeader: React.FC<RunHeaderProps> = ({
  run,
  blocks,
  now,
  actions,
  variant = "docked",
  showWorkflowName = false,
  onDecide,
  decision,
  aside,
  onOpenRun,
  className
}) => {
  const sheet = variant === "sheet";
  const view = runStatusView(run);
  const can = runActions(run, blocks);
  const elapsed = runElapsedMs(run, now);
  const { title, cause } = headline(run, blocks);
  const asks = (run.pendingPersonGates ?? 0) > 0;
  const failed = view.icon === "failed" || view.icon === "interrupted";
  const [confirm, setConfirm] = useState<"cancel" | "delete-temp" | null>(null);

  const started = run.startedAt ?? run.queuedAt;
  const buttonClass = cn("whitespace-nowrap", sheet && "h-10 flex-1 basis-[calc(50%-0.25rem)] text-ui");
  const spinner = <Loader2 size={13} aria-hidden className="motion-safe:animate-spin" />;
  const facts: React.ReactNode[] = [
    ...(showWorkflowName ? [<span key="workflow">{run.workflowName}</span>] : []),
    <span key="trigger">{startedByText(run)}</span>,
    <span key="started" title={started}>
      {run.startedAt ? "Started" : "Queued"} {formatClock(started, now)}
    </span>,
    ...(elapsed !== null
      ? [
          <span key="took" className={cn(view.live && "text-neutral-200")}>
            {formatStepDuration(elapsed)}
          </span>
        ]
      : []),
    ...(!run.tempProject && run.projectPath
      ? [
          <span key="project" title={run.projectPath}>
            {basename(run.projectPath)}
          </span>
        ]
      : []),
    <span key="id" className="font-mono" title={run.id}>
      #{run.id.slice(0, 8)}
    </span>
  ];

  return (
    <header className={cn("space-y-3 px-4", sheet ? "py-4" : "py-3", className)}>
      <div className="flex min-w-0 items-start gap-2.5">
        <span className="flex h-6 shrink-0 items-center">
          <StatusGlyph icon={view.icon} size={18} asks={asks} />
        </span>
        <div className="min-w-0 flex-1">
          <h3 className="flex min-w-0 flex-wrap items-center gap-x-2 text-title font-semibold text-neutral-50">
            <span className="min-w-0 [overflow-wrap:anywhere]">{title}</span>
            {run.test ? <Badge>Test</Badge> : null}
          </h3>
          {cause ? (
            <p title={cause} className={cn("mt-0.5 line-clamp-4 text-ui [overflow-wrap:anywhere]", failed ? "text-danger" : "text-neutral-300")}>
              {cause}
            </p>
          ) : null}
          <p className="mt-1 flex min-w-0 flex-wrap items-center gap-x-3 text-xs leading-5 tabular-nums text-neutral-400">
            {facts}
          </p>
          {run.retryOf || run.parentRunId ? (
            <p className="flex flex-wrap items-center gap-x-3 text-xs leading-5 text-neutral-400">
              {run.retryOf ? <LinkToRun label="Retry of" runId={run.retryOf} onOpenRun={onOpenRun} sheet={sheet} /> : null}
              {run.parentRunId ? (
                <LinkToRun label="Started by run" runId={run.parentRunId} onOpenRun={onOpenRun} sheet={sheet} />
              ) : null}
            </p>
          ) : null}
          <TempProjectLine
            run={run}
            now={now}
            sheet={sheet}
            busy={actions.busy === "delete-temp"}
            onDelete={() => setConfirm("delete-temp")}
            canDelete={can.deleteTempProject}
          />
        </div>
      </div>

      {actions.error ? <RailNotice onDismiss={actions.dismissError}>{actions.error}</RailNotice> : null}

      {decision}

      <div className="flex flex-wrap items-center gap-2">
        {asks && onDecide ? (
          <Button type="button" size="sm" className={buttonClass} onClick={onDecide}>
            Decide
          </Button>
        ) : null}
        {can.retryFromFailed ? (
          <Button type="button" size="sm" className={buttonClass} disabled={actions.busy !== null} onClick={actions.retryFromFailed}>
            {actions.busy === "retry-failed" ? spinner : <StepForward size={13} aria-hidden />}
            Retry from failed block
          </Button>
        ) : null}
        {can.retry ? (
          <Button type="button" size="sm" variant="secondary" className={buttonClass} disabled={actions.busy !== null} onClick={actions.retry}>
            {actions.busy === "retry" ? spinner : <RotateCcw size={13} aria-hidden />}
            Retry run
          </Button>
        ) : null}
        {can.cancel ? (
          <Button type="button" size="sm" variant="secondary" className={buttonClass} disabled={actions.busy !== null} onClick={() => setConfirm("cancel")}>
            {actions.busy === "cancel" ? spinner : <Ban size={13} aria-hidden />}
            Cancel run
          </Button>
        ) : null}
        {aside ? <span className="ml-auto">{aside}</span> : null}
      </div>

      {confirm === "cancel" ? (
        <ConfirmDialog
          open
          title="Cancel this run?"
          message="Its running blocks stop now — agents are interrupted and processes killed. Blocks that finished keep their results."
          confirmLabel="Cancel run"
          onCancel={() => setConfirm(null)}
          onConfirm={() => {
            setConfirm(null);
            actions.cancel();
          }}
        />
      ) : null}
      {confirm === "delete-temp" ? (
        <ConfirmDialog
          open
          title="Delete the temporary project?"
          message={
            <>
              <span className="break-all font-mono text-xs text-neutral-300">{run.tempProject?.path}</span> and
              everything the run left in it are deleted now, instead of when it expires.
            </>
          }
          confirmLabel="Delete now"
          onCancel={() => setConfirm(null)}
          onConfirm={() => {
            setConfirm(null);
            actions.deleteTempProject();
          }}
        />
      ) : null}
    </header>
  );
};

/** A temporary project's fate, and the way to delete it before its time. */
const TempProjectLine: React.FC<{
  run: WorkflowRunSummary;
  now: number;
  sheet: boolean;
  canDelete: boolean;
  busy: boolean;
  onDelete: () => void;
}> = ({ run, now, sheet, canDelete, busy, onDelete }) => {
  const temp = run.tempProject;
  if (!temp) return null;
  const expires = temp.deleteAfter ? formatClock(temp.deleteAfter, now) : "";
  const Icon = temp.deleted ? FolderX : FolderGit2;
  return (
    <div className="mt-1 flex min-w-0 flex-wrap items-center gap-x-2 text-xs leading-5 text-neutral-400">
      <span className="flex min-w-0 items-center gap-1.5" title={temp.path}>
        <Icon size={12} aria-hidden className="shrink-0 text-neutral-500" />
        <span className="truncate">
          Temporary project · {temp.deleted ? "deleted" : expires ? `kept until ${expires}` : basename(temp.path)}
        </span>
      </span>
      {canDelete ? (
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={onDelete}
          disabled={busy}
          className={cn("-ml-1 text-neutral-400 can-hover:hover:text-danger", sheet ? "h-10" : "h-6 px-1.5")}
        >
          {busy ? <Loader2 size={12} aria-hidden className="motion-safe:animate-spin" /> : <Trash2 size={12} aria-hidden />}
          Delete temp project now
        </Button>
      ) : null}
    </div>
  );
};

const LinkToRun: React.FC<{
  label: string;
  runId: string;
  sheet: boolean;
  onOpenRun?: (runId: string) => void;
}> = ({ label, runId, sheet, onOpenRun }) =>
  onOpenRun ? (
    <button
      type="button"
      onClick={() => onOpenRun(runId)}
      className={cn(
        "inline-flex items-center gap-1 rounded underline-offset-2 transition-colors duration-150 can-hover:hover:text-neutral-100 can-hover:hover:underline",
        FOCUS_RING,
        sheet && "min-h-10"
      )}
    >
      {label} <span className="font-mono">#{runId.slice(0, 8)}</span>
    </button>
  ) : (
    <span>
      {label} <span className="font-mono">#{runId.slice(0, 8)}</span>
    </span>
  );
