/**
 * The one shape of a roster row: agents, shells, delegated chats, the thread
 * itself and a workflow's coordinator.
 *
 * A wide roster gives every row one 32px line — state, name, what it is doing,
 * what it runs on, how long — in fixed columns, so a dozen agents are read
 * down, not across. A narrow one (the roster is a size container) stacks the
 * activity under the name. **The height never depends on the data**: a roster
 * that reflows while the pointer is over it moves the click target out from
 * under the user, and with a live agent updating twice a second it would never
 * be still.
 */

import React from "react";
import { Check } from "lucide-react";

import { cn } from "../../../lib/cn";
import { ActivityPulse } from "../../ui/activity-pulse";
import { ElapsedTicker, StatusDot } from "../primitives";
import { elapsedBetween } from "../primitives/elapsed";
import type { ChatTone } from "../primitives/tone";
import { TaskStopButton, type TaskStop } from "./TaskStopButton";

export const ROSTER_ROW = cn(
  "group grid h-[2.875rem] w-full shrink-0 grid-cols-[1rem_minmax(0,1fr)_auto] grid-rows-[1.25rem_1.125rem] content-center items-center gap-x-2.5 rounded-lg px-4 text-left",
  "[@container(min-width:36rem)]:h-8 [@container(min-width:36rem)]:grid-cols-[1rem_minmax(0,14rem)_minmax(0,1fr)_minmax(0,11rem)_3.5rem] [@container(min-width:36rem)]:grid-rows-1 [@container(min-width:36rem)]:gap-x-2.5",
  "coarse:[@container(min-width:36rem)]:h-10",
  "transition-[color,background-color,opacity] duration-150 motion-reduce:transition-none"
);

/** A row that opens something. */
export const ROSTER_ROW_BUTTON =
  "ac-press can-hover:hover:bg-neutral-800/50 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent";

/** How a row leaves: finished ones step back, then fade once the turn settled. */
export function rosterRowPresence(fading: boolean, settled: boolean): string | false {
  if (fading) return "pointer-events-none opacity-0 duration-300";
  return settled && "opacity-70 can-hover:hover:opacity-100";
}

/** The column is cut at its end, and what an agent has spent is the part that moves: it goes first. */
export function tokensFirst(metrics: readonly string[]): string[] {
  const spent = (part: string): boolean => part.endsWith(" tok");
  return [...metrics.filter(spent), ...metrics.filter((part) => !spent(part))];
}

/**
 * The state column: moving bars while it works, a tick once it is done, a dot
 * for everything else (a pinging one wants the user).
 */
export function RosterStateMark({
  tone,
  pulse = false,
  ping = false,
  label
}: {
  tone: ChatTone;
  pulse?: boolean;
  ping?: boolean;
  label?: string;
}): React.ReactElement {
  if (pulse) return <ActivityPulse size={10} {...(label ? { label } : {})} />;
  if (tone === "ok") return <Check size={13} aria-hidden className="text-neutral-400" />;
  return <StatusDot tone={tone} size="xs" ping={ping} {...(label ? { label } : {})} />;
}

/** What it runs on. Under a name there is room for the words or for these, and the words say more. */
function MetricParts({ parts }: { parts: readonly string[] }): React.ReactElement {
  return (
    <>
      {parts[0]}
      {parts.length > 1 ? (
        <span className="hidden [@container(min-width:36rem)]:inline"> · {parts.slice(1).join(" · ")}</span>
      ) : null}
    </>
  );
}

export function RosterRowCells({
  mark,
  name,
  nameClassName,
  tag,
  activity,
  activityClassName,
  metrics,
  startedAt,
  endedAt,
  live,
  stoppable = false
}: {
  mark: React.ReactNode;
  name: React.ReactNode;
  nameClassName?: string;
  /** A short word after the name: a role, a kind. */
  tag?: React.ReactNode;
  activity: React.ReactNode;
  activityClassName?: string;
  /** Parts are joined by dots, and a narrow roster keeps the first alone. */
  metrics?: React.ReactNode | readonly string[];
  startedAt: string | null;
  endedAt: string | null;
  live: boolean;
  /** A Stop is pinned over the end of the metrics ({@link RosterRowFrame}): they end before it. */
  stoppable?: boolean;
}): React.ReactElement {
  return (
    <>
      <span className="col-start-1 row-start-1 flex items-center justify-center">{mark}</span>
      <span className="col-start-2 row-start-1 flex min-w-0 items-center gap-1.5">
        <span className={cn("min-w-0 truncate text-ui font-medium text-neutral-100", nameClassName)}>{name}</span>
        {tag}
      </span>
      <span
        className={cn(
          "col-start-2 row-start-2 min-w-0 truncate text-xs text-neutral-400",
          "[@container(min-width:36rem)]:col-start-3 [@container(min-width:36rem)]:row-start-1",
          activityClassName
        )}
      >
        {activity}
      </span>
      <span
        className={cn(
          "col-start-3 row-start-2 min-w-0 max-w-40 truncate text-right text-xs tabular-nums text-neutral-500",
          "[@container(min-width:36rem)]:col-start-4 [@container(min-width:36rem)]:row-start-1 [@container(min-width:36rem)]:max-w-none",
          stoppable && "invisible max-w-14 [@container(min-width:36rem)]:visible [@container(min-width:36rem)]:pr-14"
        )}
      >
        {Array.isArray(metrics) ? <MetricParts parts={metrics} /> : metrics}
      </span>
      <span
        className={cn(
          "col-start-3 row-start-1 justify-self-end whitespace-nowrap text-right text-xs tabular-nums text-neutral-400",
          "[@container(min-width:36rem)]:col-start-5"
        )}
      >
        {/* A run whose host kept no times reads as over before it began: no time beats "0s". */}
        {!live && elapsedBetween(startedAt, endedAt) === "0s" ? null : <ElapsedTicker startedAt={startedAt} endedAt={endedAt} live={live} />}
      </span>
    </>
  );
}

/**
 * A row and, while it can be stopped, its own Stop: beside the row's button
 * and never inside it — a button in a button — pinned over the end of the
 * metrics, so the times stay in their column. The frame is there with or
 * without a Stop: a row whose Stop comes and goes keeps its element, so it
 * neither replays its entry nor drops focus.
 */
export function RosterRowFrame({
  label,
  title,
  stop,
  children
}: {
  label: string;
  title?: string;
  stop: TaskStop | null;
  children: React.ReactElement;
}): React.ReactElement {
  return (
    <div className="relative">
      {children}
      {stop ? (
        <span className="absolute bottom-0.5 right-2.5 flex items-center [@container(min-width:36rem)]:inset-y-0 [@container(min-width:36rem)]:right-[4.625rem]">
          <TaskStopButton label={label} stop={stop} {...(title ? { title } : {})} />
        </span>
      ) : null}
    </div>
  );
}

/** A named group inside the roster, with what is live in it. */
export function RosterSection({
  icon,
  title,
  live,
  ...rest
}: {
  icon: React.ReactNode;
  title: React.ReactNode;
  live?: React.ReactNode;
} & Omit<React.HTMLAttributes<HTMLDivElement>, "title">): React.ReactElement {
  return (
    <div {...rest} className="flex shrink-0 items-center gap-2.5 px-4 pb-0.5 pt-3 text-xs font-medium text-neutral-400">
      <span aria-hidden className="flex w-4 shrink-0 justify-center">{icon}</span>
      <span>{title}</span>
      {live ? <span className="font-normal tabular-nums text-neutral-500">{live}</span> : null}
    </div>
  );
}
