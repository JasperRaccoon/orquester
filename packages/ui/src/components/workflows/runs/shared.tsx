/**
 * The small pieces every run component draws with: the status glyph and its
 * colours (semantic tokens only, so every scheme reads native), the ticking
 * clock for live durations, and the narrow API the run components call.
 */

import React, { useEffect, useState } from "react";
import {
  Ban,
  CircleCheck,
  CircleDashed,
  CircleSlash,
  CircleStop,
  CircleX,
  Clock3,
  Hourglass,
  OctagonX,
  type LucideIcon
} from "lucide-react";

import type { WorkflowRunSummary } from "@orquester/api";

import type { ApiClient } from "../../../lib/api-client";
import { cn } from "../../../lib/cn";
import { runTriggerText, type RunTone } from "../../../lib/workflows/format";
import type { WorkflowsApi } from "../../../lib/workflows/store";
import type { StatusIcon, StatusView } from "../../../lib/workflows/run-view";
import { ActivityPulse } from "../../ui/activity-pulse";

/**
 * The routes the run components call: the workflows store's own (loads,
 * Run now) and the run view's — `ApiClient` satisfies it; checks pass a fake.
 */
export type WorkflowRunsApi = WorkflowsApi &
  Pick<
    ApiClient,
    | "getWorkflowNodeOutput"
    | "openWorkflowNodeLog"
    | "readWorkflowNodeLogWindow"
    | "cancelWorkflowRun"
    | "deleteWorkflowRunTempProject"
  >;

export type RunsVariant = "docked" | "sheet";

/** What started a run. The daemon calls a manual one "Run now", which beside a run reads as a button. */
export function startedByText(run: WorkflowRunSummary): string {
  const text = runTriggerText(run);
  return run.trigger.kind === "manual" && text === "Run now" ? "By hand" : text;
}

export const FOCUS_RING = "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

/**
 * A status's words. Colour only where it says something: work running now is
 * the accent, a failure is red. What merely waits its turn, was cancelled or
 * never ran is quiet; a decision only the user can take is the caller's
 * (`asks`).
 */
export function statusText(view: Pick<StatusView, "icon">): string {
  switch (view.icon) {
    case "running":
      return "text-accent";
    case "succeeded":
    case "stopped":
      return "text-ok";
    case "failed":
    case "interrupted":
      return "text-danger";
    default:
      return "text-neutral-400";
  }
}

const ICONS: Record<Exclude<StatusIcon, "running">, LucideIcon> = {
  pending: CircleDashed,
  queued: Clock3,
  waiting: Hourglass,
  succeeded: CircleCheck,
  failed: CircleX,
  skipped: CircleSlash,
  cancelled: Ban,
  stopped: CircleStop,
  interrupted: OctagonX
};

/**
 * A status as its sign, always in the same square: the moving bars for work
 * running now, a dot for a decision that waits for the user (`asks`), else an
 * icon in the status's colour.
 */
export const StatusGlyph: React.FC<{
  icon: StatusIcon;
  /** Kept for callers that hold a whole `StatusView`; the icon decides the colour. */
  tone?: RunTone;
  size?: number;
  asks?: boolean;
  className?: string;
}> = ({ icon, size = 14, asks = false, className }) => {
  if (asks || icon === "running") {
    return (
      <span
        aria-hidden
        className={cn("inline-flex shrink-0 items-center justify-center", className)}
        style={{ width: size, height: size }}
      >
        {asks ? (
          <span className="h-2 w-2 rounded-full bg-warn" />
        ) : (
          <ActivityPulse size={Math.round(size * 0.78)} />
        )}
      </span>
    );
  }
  const Icon = ICONS[icon] ?? CircleDashed;
  return <Icon size={size} aria-hidden className={cn("shrink-0", statusText({ icon }), icon === "pending" && "text-neutral-600", className)} />;
};

/**
 * A clock for live durations: every second while `live`, else every 30 s
 * (relative times).
 */
export function useNow(live: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), live ? 1_000 : 30_000);
    return () => clearInterval(timer);
  }, [live]);
  return now;
}

/** A section label inside a run panel ("Account", "Passes"). */
export const RunSectionLabel: React.FC<{ children: React.ReactNode; className?: string; aside?: React.ReactNode }> = ({
  children,
  className,
  aside
}) => (
  <div className={cn("flex items-center gap-2", className)}>
    <span className="text-xs font-medium text-neutral-400">{children}</span>
    {aside ? <span className="ml-auto flex items-center gap-1">{aside}</span> : null}
  </div>
);

/** Text of an unknown error, for a failed action's inline message. */
export function errorText(error: unknown, fallback = "Something went wrong."): string {
  if (error instanceof Error && error.message.trim()) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  return fallback;
}
