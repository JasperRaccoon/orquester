/**
 * The status line that sits between the timeline and the banner dock (§7.6):
 * what the agent is doing and for how long, then on the right the thread's goal
 * (goals §8.2), its plan, the files of the last checkpoint, the chat's Orquester
 * tools (unified MCP §9.2) and how full the context is.
 *
 * Quiet by default: an idle chat reads "Ready" and nothing on the line has a
 * colour. The moving bars (`ActivityPulse`) mean the turn is running; a red dot
 * means the chat is cut off.
 *
 * **Anything that changes every second is a self-ticking leaf.** The elapsed
 * readout is an {@link ElapsedTicker} — a DOM write, zero React commits — and
 * the label's text is swapped in place rather than remounted, so a
 * `Starting… → Working → Read 3 files` progression never re-measures the line.
 * *T3: `MessagesTimeline.tsx:267-272` ("nowIso is intentionally excluded —
 * self-ticking components handle it") and `:2890` (`WorkingTimer`).*
 *
 * The row's height is fixed and every optional chip keeps a stable order, so
 * the line never reflows as facts arrive mid-turn.
 */

import React from "react";
import { FileDiff } from "lucide-react";
import { cn } from "../../../lib/cn";
import type { ChatStatusLineProps } from "../contracts";
import { ActivityPulse } from "../../ui/activity-pulse";
import { ElapsedTicker, StatusDot } from "../primitives";
import { ContextMeter } from "./ContextMeter";
import { deriveContextMeter } from "./context-meter";
import { GoalChip } from "./GoalChip";
import type { GoalActionModel } from "./goal-chip";
import { PlanProgress } from "./PlanProgress";
import { resolveStatusLine } from "./status-line";
import { ToolsChip } from "./ToolsChip";

/** Stable empties, so a thread without goal actions never churns the chip's props. */
const NO_GOAL_ACTIONS: readonly GoalActionModel[] = [];
const noGoalAction = (): void => {};

export function ChatStatusLine({
  sessionId,
  connection,
  turnStartedAt,
  activityLabel,
  tokensUsed,
  contextMaxTokens,
  autoCompactAtTokens,
  totalProcessedTokens,
  reportsContextWindow,
  compactsAutomatically = null,
  activePlan,
  onCompact,
  onChangeLimit = null,
  latestCheckpoint,
  modelLabel = null,
  goal = null,
  goalHeldForUpdate = false,
  goalActions = NO_GOAL_ACTIONS,
  goalActionsNote = null,
  onGoalAction = noGoalAction
}: ChatStatusLineProps): React.ReactElement {
  const status = resolveStatusLine({ connection, turnStartedAt, activityLabel });
  const meter = React.useMemo(
    () =>
      deriveContextMeter({
        usedTokens: tokensUsed,
        maxTokens: contextMaxTokens,
        autoCompactAtTokens,
        totalProcessedTokens,
        reportsContextWindow,
        compactsAutomatically
      }),
    [
      tokensUsed,
      contextMaxTokens,
      autoCompactAtTokens,
      totalProcessedTokens,
      reportsContextWindow,
      compactsAutomatically
    ]
  );
  const checkpointFiles = latestCheckpoint?.files.length ?? 0;

  return (
    // Deliberately not a live region: the activity label changes every few
    // seconds while a turn runs, and an `aria-live` here would read the whole
    // line out on every tool call. The banner dock and the roster carry the
    // announcements that actually need one.
    <div data-session-id={sessionId} aria-label="Thread status" className="w-full shrink-0">
      {/* Inset to the composer's own text, so the two read as one column. */}
      <div className="mx-auto flex h-8 w-full max-w-3xl min-w-0 items-center gap-0.5 pl-4 pr-2.5 text-xs coarse:h-9 short:h-6 coarse:short:h-8">
        <span className="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
          {status.live ? <ActivityPulse size={10} /> : status.tone === "danger" ? <StatusDot tone="danger" size="xs" /> : null}
          <span
            className={cn(
              "min-w-0 truncate",
              status.live ? "text-neutral-200" : status.tone === "danger" ? "text-danger" : "text-neutral-500"
            )}
            title={status.label}
          >
            {status.label}
          </span>
          {status.ticking && turnStartedAt !== null ? (
            <span className={cn("shrink-0 tabular-nums text-neutral-500", goal !== null && "max-[379px]:hidden")}>
              <ElapsedTicker startedAt={turnStartedAt} live />
            </span>
          ) : null}
        </span>

        {/* Goals §8.2: the goal's slot, before the plan chip. The chip renders
            nothing for a finished goal, so the line never keeps a gap. A
            goal a deploy holds (§5.7) keeps the in-motion tone. */}
        {goal !== null ? (
          <GoalChip
            sessionId={sessionId}
            goal={goal}
            turnRunning={status.ticking}
            heldForUpdate={goalHeldForUpdate}
            actions={goalActions}
            actionsNote={goalActionsNote}
            onAction={onGoalAction}
          />
        ) : null}

        {activePlan && activePlan.steps.length > 0 ? (
          <PlanProgress sessionId={sessionId} plan={activePlan} running={status.ticking} crowded={goal !== null} />
        ) : null}

        {checkpointFiles > 0 && latestCheckpoint ? (
          // Below `sm` the row has no width to spare: the checkpoint gives its
          // share back (the changed-files card in the timeline still says it).
          <span
            className="hidden h-6 shrink-0 items-center gap-1 px-1.5 text-neutral-500 sm:flex"
            title={`Checkpoint at turn ${latestCheckpoint.checkpointTurnCount}`}
          >
            <FileDiff size={12} aria-hidden />
            <span className="tabular-nums">
              {checkpointFiles} {checkpointFiles === 1 ? "file" : "files"}
            </span>
          </span>
        ) : null}

        {/* Unified MCP §7.6: this chat's Orquester tool grants, before the
            context meter; it renders nothing until the daemon answered. */}
        <ToolsChip sessionId={sessionId} />

        {meter ? (
          <ContextMeter
            sessionId={sessionId}
            model={meter}
            modelLabel={modelLabel}
            onCompact={onCompact}
            onChangeLimit={onChangeLimit}
          />
        ) : null}
      </div>
    </div>
  );
}

export default ChatStatusLine;
