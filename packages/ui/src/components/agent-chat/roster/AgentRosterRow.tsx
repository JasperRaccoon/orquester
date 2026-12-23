// Ported from T3 Code (MIT): apps/web/src/components/AgentsPanel.tsx:139-192

/**
 * One roster row — the agent rows and the thread's own `main` row (§7.6).
 *
 * The shape — columns, fixed height, how a narrow roster stacks it — is
 * `RosterRow.tsx`, shared by every row. Every slot is always rendered: the
 * token count shows `— tok` rather than disappearing.
 *
 * *T3: `AgentsPanel.tsx:1-12` (the visualization rules) and `:158` (the grid).*
 */

import React from "react";
import { Bot, Repeat, Target, Terminal } from "lucide-react";
import type { RuntimeSubagent } from "@orquester/api/agent-chat";
import { isTerminalSubagentStatus, type TaskStopControl } from "../../../lib/agent-chat/roster.logic";
import { cn } from "../../../lib/cn";
import { Badge } from "../../ui/badge";
import type { ChatTone } from "../primitives/tone";
import { agentActivityText, rosterRoleChip, rosterRowMetrics } from "./format";
import { rosterRowTicks, rosterRowVisual, rosterStatusVisual } from "./roster-rows";
import { ROSTER_ROW, ROSTER_ROW_BUTTON, RosterRowCells, RosterRowFrame, RosterStateMark, rosterRowPresence, tokensFirst } from "./RosterRow";
import { taskStop } from "./TaskStopButton";

/**
 * The identity glyph: a bot for an agent, and for the two rows that drive work
 * rather than do it, what they are — a loop repeats, a goal is a target.
 */
export function rosterRowIcon(agent: Pick<RuntimeSubagent, "kind">): typeof Bot {
  if (agent.kind === "loop") return Repeat;
  if (agent.kind === "goal") return Target;
  return Bot;
}

export interface AgentRosterRowProps {
  agent: RuntimeSubagent;
  /** Rendered, but on its way out after the turn settled (§7.6). */
  fading?: boolean;
  /** Under its phase's own heading, which is then not repeated beside the name. */
  inPhase?: boolean;
  /** This agent's timeline is the one open in the main area. */
  active?: boolean;
  onOpen: (agentId: string) => void;
  /**
   * The task's own Stop (`taskStopControl` of this row): `"hidden"` — or
   * absent — shows none. `onStopTask` gets the row's id.
   */
  stopControl?: TaskStopControl;
  onStopTask?: (taskId: string) => void;
}

export function AgentRosterRow({
  agent,
  inPhase = false,
  fading = false,
  active = false,
  onOpen,
  stopControl = "hidden",
  onStopTask
}: AgentRosterRowProps): React.ReactElement {
  // A live loop stands `Scheduled` and a live goal `Active`: neither is an
  // agent working.
  const visuals = rosterRowVisual(agent);
  // A spawn batch that goes idle is just idle — it has no run of its own to
  // resume. *T3: `AgentsPanel.tsx:142-143`.*
  const statusLabel =
    agent.kind === "subagent_batch" && agent.status === "idle" ? "Idle" : visuals.label;
  const activity = agentActivityText(agent);
  const role = rosterRoleChip(inPhase ? { ...agent, phaseTitle: null } : agent);
  const metrics = tokensFirst(rosterRowMetrics(agent));
  // A plain agent needs no glyph: the state column already leads the row. A
  // loop and a goal say what they are.
  const Icon = agent.kind === "loop" || agent.kind === "goal" ? rosterRowIcon(agent) : null;
  const stop = taskStop(stopControl, agent.id, onStopTask);

  return (
    <RosterRowFrame label={agent.title} stop={stop}>
      <button
        type="button"
        onClick={() => onOpen(agent.id)}
        aria-label={`${agent.title} — ${statusLabel}`}
        data-agent-id={agent.id}
        data-status={agent.status}
        data-agent-kind={agent.agentKind}
        className={cn(
          // `ac-enter` is a one-shot on insertion: a row that updates in place
          // keeps the same element, so a spawn animates and a status change does
          // not. *T3: `AgentsPanel.tsx:4-5` — "Activity and completion update
          // rows in place".*
          "ac-enter",
          ROSTER_ROW,
          ROSTER_ROW_BUTTON,
          active && "bg-neutral-800",
          rosterRowPresence(fading, isTerminalSubagentStatus(agent.status))
        )}
      >
        <RosterRowCells
          mark={<RosterStateMark tone={visuals.tone} pulse={visuals.pulse} />}
          name={
            <>
              {Icon ? <Icon size={13} aria-hidden className="mr-1.5 inline-block align-[-2px] text-neutral-400" /> : null}
              {agent.title}
            </>
          }
          tag={role ? <span className="min-w-12 max-w-28 shrink-[2] truncate text-xs text-neutral-500">{role}</span> : null}
          activity={activity ?? statusLabel}
          activityClassName={agent.status === "failed" ? "text-danger-300" : undefined}
          metrics={metrics}
          startedAt={agent.startedAt}
          endedAt={agent.completedAt}
          live={rosterRowTicks(agent.status)}
          stoppable={stop !== null}
        />
        <span className="sr-only">{statusLabel}</span>
      </button>
    </RosterRowFrame>
  );
}

/**
 * A background shell's row (§7.6).
 *
 * A shell is a command, not a persona: it has no model, spends no tokens and
 * calls no tools. Its row carries the one fact a process has — running, or how
 * it exited — with the terminal glyph and, once it ended, the exit code as a
 * badge whose tone says success or failure at a glance.
 */
export function BackgroundShellRow({
  agent,
  fading = false,
  active = false,
  onOpen,
  stopControl = "hidden",
  onStopTask
}: AgentRosterRowProps): React.ReactElement {
  const visuals = rosterStatusVisual(agent.status);
  const activity = agentActivityText(agent) ?? visuals.label;
  const live = rosterRowTicks(agent.status);
  const exit = typeof agent.exitCode === "number" && !live ? agent.exitCode : null;
  const stop = taskStop(stopControl, agent.id, onStopTask);

  return (
    <RosterRowFrame label={agent.title} stop={stop}>
      <button
        type="button"
        onClick={() => onOpen(agent.id)}
        aria-label={`${agent.title} — background shell, ${activity}`}
        data-agent-id={agent.id}
        data-status={agent.status}
        data-agent-kind={agent.agentKind}
        className={cn(
          "ac-enter",
          ROSTER_ROW,
          ROSTER_ROW_BUTTON,
          active && "bg-neutral-800",
          rosterRowPresence(fading, isTerminalSubagentStatus(agent.status))
        )}
      >
        <RosterRowCells
          mark={
            live ? (
              <RosterStateMark tone={visuals.tone} pulse={visuals.pulse} />
            ) : (
              <Terminal size={13} aria-hidden className="text-neutral-500" />
            )
          }
          name={agent.title}
          activity={activity}
          activityClassName={agent.status === "failed" ? "text-danger-300" : undefined}
          metrics={
            exit !== null ? (
              <Badge tone={exit === 0 ? "ok" : "danger"} data-shell-exit={exit}>
                exit {exit}
              </Badge>
            ) : null
          }
          startedAt={agent.startedAt}
          endedAt={agent.completedAt}
          live={live}
          stoppable={stop !== null}
        />
        <span className="sr-only">{visuals.label}</span>
      </button>
    </RosterRowFrame>
  );
}

export interface RosterMainRowProps {
  title: string;
  tone: ChatTone;
  pulse: boolean;
  /**
   * The act-now halo, D's one "at most one dot on screen should ever ping"
   * affordance. The thread's own row is where it belongs in this surface: the
   * roster's other rows are agents doing their job, and only the parent can be
   * *waiting on the user*.
   */
  ping?: boolean;
  statusLabel: string;
  activityLabel: string | null;
  /** Present while a drill-in is open: the row becomes the way back. */
  onOpen?: (() => void) | undefined;
  startedAt: string | null;
  endedAt: string | null;
  live: boolean;
  metrics: string[];
}

/**
 * The thread's own row, first in the list and never interactive: you are
 * already looking at it. It has the same columns, so the roster reads as one
 * list rather than a header plus a list.
 */
export function RosterMainRow({
  title,
  tone,
  pulse,
  ping = false,
  statusLabel,
  activityLabel,
  startedAt,
  endedAt,
  live,
  metrics,
  onOpen
}: RosterMainRowProps): React.ReactElement {
  const Tag = onOpen ? "button" : "div";
  return (
    <Tag
      {...(onOpen ? { type: "button" as const, onClick: onOpen } : {})}
      className={cn(ROSTER_ROW, onOpen ? ROSTER_ROW_BUTTON : "cursor-default")}
      data-roster-main="true"
    >
      <RosterRowCells
        mark={<RosterStateMark tone={tone} pulse={pulse} ping={ping} label={statusLabel} />}
        name={title}
        activity={activityLabel ?? statusLabel}
        metrics={tokensFirst(metrics)}
        startedAt={startedAt}
        endedAt={endedAt}
        live={live}
      />
      <span className="sr-only">{statusLabel}</span>
    </Tag>
  );
}
