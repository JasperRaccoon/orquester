import React from "react";
import { Circle, Target } from "lucide-react";
import { cn } from "../../lib/cn";
import { goalSummaryMarker } from "../../lib/agent-chat/goal.logic";
import { useSessionActivity } from "../../store/app";
import { ActivityPulse } from "./activity-pulse";
import type { AgentChatBackgroundLiveness, AgentChatGoalSummary } from "@orquester/api";
import type { SessionStatus } from "../../types";

/**
 * Per-session status light shown on tabs and grid-cell headers, driven entirely
 * by the daemon's authoritative activity snapshot (see {@link useSessionActivity}):
 *   • moving bars  — working (agent/PTY busy); still bars: only watching
 *   • amber pulse  — waiting / needs your input
 *   • green pulse  — finished, or a bell rang (awaiting the user)
 *   • green        — finished, and read on this device
 *   • gray         — idle: nothing to look at
 *   • gray ring    — the process has exited
 *
 * Subscribes to just this session's activity slice, so only its own dot
 * re-renders when the session transitions.
 */
export const SessionStatusDot: React.FC<{
  sessionId: string;
  status: SessionStatus;
  /**
   * A chat session's background-liveness column, read straight off
   * `SessionSummary` — this surface re-derives nothing.
   *
   * `"monitoring"` (a watch loop still running after the turn settled) borrows
   * the in-motion colour **without its pulse**: it is not finished, but nothing
   * is asking for the user either. `"working"` is already folded into
   * `activity.state` by the daemon and needs nothing here.
   */
  backgroundLiveness?: AgentChatBackgroundLiveness | null;
  /**
   * This device has not looked at the thread since its latest turn finished.
   * It only decides whether a finished dot pulses; the daemon decides that it
   * is finished. Omitted: never dimmed.
   */
  unread?: boolean;
  /**
   * The thread's unfinished goal, off `SessionSummary`: a small target before
   * the dot, its tone and label from `goalSummaryMarker`. A goal it cannot read
   * draws nothing.
   */
  goal?: AgentChatGoalSummary | null;
  className?: string;
}> = ({ sessionId, status, backgroundLiveness, unread, goal, className }) => {
  const activity = useSessionActivity(sessionId);
  const marker = goalSummaryMarker(goal);
  // With a goal the dot and its target travel as one inline unit, and the
  // caller's class (a margin, usually) moves to that unit.
  const withGoal = (dot: (dotClassName: string | undefined) => React.ReactElement): React.ReactElement =>
    marker === null ? (
      dot(className)
    ) : (
      <span className={cn("inline-flex shrink-0 items-center gap-0.5", className)}>
        <span
          role="img"
          aria-label={marker.label}
          title={marker.label}
          className={cn(
            "inline-flex shrink-0",
            marker.tone === "info" ? "text-info-300" : "text-warn-300"
          )}
        >
          <Target size={9} strokeWidth={2.5} aria-hidden />
        </span>
        {dot(undefined)}
      </span>
    );
  if (status === "exited") {
    return withGoal((dotClassName) => (
      <Circle
        size={7}
        aria-label="Exited"
        className={cn("shrink-0 fill-transparent text-neutral-600", dotClassName)}
      />
    ));
  }
  const state = activity?.state ?? "idle";
  const attention = activity?.attention ?? null;
  // Monitoring only reads through where nothing louder is showing: the daemon
  // resolves a monitoring thread to `idle` with NO "finished" stamp precisely so
  // that a settled turn whose watch loops are still running isn't called
  // finished. Anything with an attention stamp or a non-idle state
  // outranks it.
  const monitoring = backgroundLiveness === "monitoring" && state === "idle" && attention === null;
  // A "finished" the user has already read still shows as finished — it just
  // stops asking for attention. `unread === undefined` means the caller has no
  // mark to offer, which must never dim anything.
  const readFinished = attention === "finished" && unread === false;
  const label = monitoring
    ? "Monitoring"
    : attention === "needs-input"
      ? "Needs your input"
      : attention === "finished"
        ? readFinished
          ? "Finished (read)"
          : "Finished"
        : attention === "bell"
          ? "Waiting for you"
          : state === "working"
            ? "Working"
            : state === "waiting"
              ? "Waiting"
              : "Idle";
  // Working, or only watching: the pulse, moving or at rest. It is not a call to act.
  if (attention === null && (state === "working" || monitoring)) {
    return withGoal((dotClassName) => <ActivityPulse active={!monitoring} label={label} className={dotClassName} />);
  }
  const waiting = attention === "needs-input" || state === "waiting";
  const settled = !waiting && attention === null;
  return withGoal((dotClassName) => (
    <Circle
      size={7}
      aria-label={label}
      className={cn(
        "shrink-0",
        waiting ? "fill-warn text-warn" : settled ? "fill-neutral-600 text-neutral-600" : "fill-ok-vivid text-ok-vivid",
        // The pulse means "act now": never a turn this client has already read.
        !settled && !readFinished && "animate-pulse motion-reduce:animate-none",
        dotClassName
      )}
    />
  ));
};
