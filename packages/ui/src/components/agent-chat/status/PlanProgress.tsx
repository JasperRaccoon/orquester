/**
 * The plan's place in the status line: one segment per step and the count, and
 * the steps themselves on a click.
 *
 * Counted from the steps, never from a stored number. The step being worked on
 * is the accent; the ones done and the ones to come are told apart by weight,
 * so the line stays quiet.
 */

import React from "react";
import { Check, ListChecks } from "lucide-react";

import { cn } from "../../../lib/cn";
import { dismissWhenChatTabLeaves } from "../../../lib/agent-chat-active-tab";
import type { ActivePlanState } from "../../../lib/agent-chat/contracts";
import { ActivityPulse } from "../../ui/activity-pulse";
import { Dropdown } from "../../ui/dropdown";
import { formatPlanProgress } from "./status-line";

/** More steps than this and the segments would be hairs: one bar takes their place. */
const MAX_SEGMENTS = 8;

type PlanStep = ActivePlanState["steps"][number];

const SEGMENT: Record<PlanStep["status"], string> = {
  completed: "bg-neutral-400",
  inProgress: "bg-accent",
  pending: "bg-neutral-700"
};

const STATUS_WORD: Record<PlanStep["status"], string> = {
  completed: "Done",
  inProgress: "Now",
  pending: "To do"
};

export function PlanProgress({
  sessionId,
  plan,
  running,
  crowded = false
}: {
  sessionId: string;
  plan: ActivePlanState;
  /** A turn is running, so the step in progress is being worked on. */
  running: boolean;
  /** The line has a goal too: a phone keeps the count and leaves the segments out. */
  crowded?: boolean;
}): React.ReactElement | null {
  const dismissOn = React.useMemo(() => dismissWhenChatTabLeaves(sessionId), [sessionId]);
  const progress = formatPlanProgress(plan);
  if (progress === null) return null;
  const done = plan.steps.filter((step) => step.status === "completed").length;
  const current = plan.steps.find((step) => step.status === "inProgress");
  return (
    <Dropdown
      align="right"
      width="w-80"
      className="p-0"
      triggerClassName="shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      role="dialog"
      ariaLabel="Plan"
      dismissOn={dismissOn}
      trigger={
        <span
          title={current ? `Plan steps completed. Now: ${current.step}` : "Plan steps completed"}
          className="ac-press inline-flex h-6 items-center gap-1.5 rounded-md px-1.5 text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 coarse:h-9"
        >
          {crowded ? <ListChecks size={12} aria-hidden className="sm:hidden" /> : null}
          <span aria-hidden className={cn("items-center gap-0.5", crowded ? "hidden sm:flex" : "flex")}>
            {plan.steps.length <= MAX_SEGMENTS ? (
              plan.steps.map((step, index) => (
                <span key={index} className={cn("h-1 w-2 rounded-full transition-colors duration-200", SEGMENT[step.status])} />
              ))
            ) : (
              <span className="h-1 w-12 overflow-hidden rounded-full bg-neutral-700">
                <span className="block h-full rounded-full bg-neutral-400" style={{ width: `${(done / plan.steps.length) * 100}%` }} />
              </span>
            )}
          </span>
          <span className="tabular-nums">
            <span className="sr-only">Plan: </span>
            {progress}
          </span>
        </span>
      }
    >
      <div className="flex max-h-[min(24rem,60dvh)] flex-col">
        <div className="flex items-center justify-between gap-3 px-3 pb-1.5 pt-2.5 text-xs font-medium text-neutral-400">
          <span>Plan</span>
          <span className="tabular-nums">{progress}</span>
        </div>
        <div className="ac-scroll-thin min-h-0 overflow-y-auto overscroll-contain px-3 pb-3">
          {plan.explanation ? <p className="select-text pb-2 text-xs text-neutral-400">{plan.explanation}</p> : null}
          <ol className="flex flex-col gap-1.5">
            {plan.steps.map((step, index) => (
              <li key={index} className="flex items-start gap-2 text-ui">
                <span className="flex h-5 w-4 shrink-0 items-center justify-center">
                  {step.status === "completed" ? (
                    <Check size={14} aria-hidden className="text-neutral-500" />
                  ) : step.status === "inProgress" ? (
                    <ActivityPulse active={running} />
                  ) : (
                    <span aria-hidden className="h-2 w-2 rounded-full border border-neutral-600" />
                  )}
                </span>
                <span
                  className={cn(
                    "min-w-0 select-text [overflow-wrap:anywhere]",
                    step.status === "inProgress" ? "font-medium text-neutral-50" : step.status === "completed" ? "text-neutral-400" : "text-neutral-200"
                  )}
                >
                  <span className="sr-only">{STATUS_WORD[step.status]}: </span>
                  {step.step}
                </span>
              </li>
            ))}
          </ol>
        </div>
      </div>
    </Dropdown>
  );
}
