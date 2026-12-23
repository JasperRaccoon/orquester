/**
 * The agent roster, docked below the composer (§7.6).
 *
 * What the product owner asked for, in the shape the Claude Code CLI has it:
 * the agents sit *below the input box* — a `main` row for the thread itself,
 * then one fixed-height row per subagent or background task with its type,
 * live description, elapsed time and tokens, with "N more" past the first few
 * — and a row can be entered to watch what that agent is doing
 * ({@link AgentDrillIn}).
 *
 * Everything about *which* rows render lives in `roster-rows.ts`, which is
 * pure and tested, because the three rules involved pull against each other:
 * active rows lead, rows past five collapse, finished rows fade at turn
 * end — and a live background row is exempt from the last two.
 *
 * *T3: `AgentsPanel.tsx:521-584` — the panel shell and its counts footer.
 * differs: T3's roster is a right-panel surface, its rows are not clickable,
 * and it neither collapses nor removes settled rows.*
 */

import React from "react";
import { ChevronDown, ChevronUp, Terminal } from "lucide-react";
import type { RuntimeSubagent } from "@orquester/api/agent-chat";
import { cn } from "../../../lib/cn";
import { ActivityPulse } from "../../ui/activity-pulse";
import type { AgentRosterMainRow, AgentRosterProps } from "../contracts";
import { formatSubagentTokenCount, formatSubagentModelLabel } from "./format";
import {
  selectRosterRows,
  type FinishedRowsPhase
} from "./roster-rows";
import {
  collapsedRosterLabel,
  partitionRosterRows,
  rosterCountLabels,
  rosterKindCounts,
  shellSectionLabel
} from "./roster-summary";
import { AgentRosterRow, BackgroundShellRow, RosterMainRow } from "./AgentRosterRow";
import { WorkflowGroup } from "./WorkflowGroup";
import { DelegateRosterRow } from "./DelegateRosterRow";
import { RosterSection } from "./RosterRow";
import { thinScrollbarWidth } from "../primitives/scrollbar";
import { taskStopControl } from "../../../lib/agent-chat/roster.logic";
import { delegatePillLabel, isDelegateLive, type DelegateChildView } from "../../../lib/agent-chat/delegates.logic";
import { lineageIcon } from "../LineageMark";

const NO_TASK_IDS: readonly string[] = [];
const NO_DELEGATES: readonly DelegateChildView[] = [];

/** The delegated chats' rows, live first: a finished one follows the agent rows' exit (`finished`). */
function delegateRosterRows(
  delegates: readonly DelegateChildView[],
  finished: FinishedRowsPhase
): Array<{ view: DelegateChildView; fading: boolean }> {
  const live = delegates.filter((view) => isDelegateLive(view.status)).map((view) => ({ view, fading: false }));
  if (finished === "removed") return live;
  const settled = delegates.filter((view) => !isDelegateLive(view.status)).map((view) => ({ view, fading: finished === "fading" }));
  return [...live, ...settled];
}

/** Matches the row's `duration-300` opacity transition. */
export const ROSTER_FADE_MS = 300;

/**
 * Where finished rows are in their exit.
 *
 * Opening a thread whose turn already ended starts at `removed`: the fade is
 * the turn *ending*, not the tab opening, and replaying it on every tab switch
 * would animate history.
 */
export function useFinishedRowsPhase(turnActive: boolean, fadeMs = ROSTER_FADE_MS): FinishedRowsPhase {
  const [phase, setPhase] = React.useState<FinishedRowsPhase>(turnActive ? "visible" : "removed");
  const wasActive = React.useRef(turnActive);

  React.useEffect(() => {
    if (turnActive) {
      wasActive.current = true;
      setPhase("visible");
      return;
    }
    if (!wasActive.current) {
      setPhase("removed");
      return;
    }
    wasActive.current = false;
    setPhase("fading");
    const timer = setTimeout(() => setPhase("removed"), fadeMs);
    return () => clearTimeout(timer);
  }, [turnActive, fadeMs]);

  return phase;
}

function mainRowVisuals(main: AgentRosterMainRow): {
  tone: "muted" | "info" | "warn" | "danger";
  pulse: boolean;
  ping: boolean;
  statusLabel: string;
} {
  // Act-now pings, in-motion breathes, broken and resting are static — the
  // three meanings colour is spent on, and the one dot in this surface allowed
  // to ping.
  if (main.awaitingUser) {
    return { tone: "warn", pulse: false, ping: true, statusLabel: "Waiting for you" };
  }
  if (main.turnActive) {
    return { tone: "info", pulse: true, ping: false, statusLabel: "Working" };
  }
  if (main.failed) {
    return { tone: "danger", pulse: false, ping: false, statusLabel: "Failed" };
  }
  return { tone: "muted", pulse: false, ping: false, statusLabel: "Idle" };
}

function mainRowMetrics(main: AgentRosterMainRow): string[] {
  const parts: string[] = [];
  const model = formatSubagentModelLabel(main.model ?? null, main.effort ?? null);
  if (model) parts.push(model);
  parts.push(
    main.tokensUsed === null || main.tokensUsed === undefined
      ? "— tok"
      : `${formatSubagentTokenCount(main.tokensUsed)} tok`
  );
  return parts;
}

/**
 * The flat rows the cap applies to: the panel's direct spawns when the fold
 * produced a panel, otherwise the raw roster.
 *
 * The fallback is not defensive padding — a client whose panel model has not
 * been folded yet (or a provider that reports tasks with no grouping at all)
 * must still show its agents rather than an empty dock.
 */
function flatRows(
  agents: readonly RuntimeSubagent[],
  panel: AgentRosterProps["panel"]
): readonly RuntimeSubagent[] {
  if (panel.workflows.length === 0 && panel.directAgents.length === 0) return agents;
  return panel.directAgents;
}

export function AgentRoster({
  sessionId,
  agents,
  panel,
  expanded,
  onExpandedChange,
  onOpenAgent,
  onOpenMain,
  main = null,
  activeAgentId = null,
  collapsed = false,
  onCollapsedChange,
  canStopTasks = false,
  stoppingTaskIds = NO_TASK_IDS,
  onStopTask,
  delegates = NO_DELEGATES
}: AgentRosterProps): React.ReactElement | null {
  const phase = useFinishedRowsPhase(main?.turnActive ?? false);
  // Without a `main` row there is no turn signal, so there is nothing to fade
  // *on*: keep every row rather than dropping finished ones on a guess.
  const finished: FinishedRowsPhase = main ? phase : "visible";
  const selection = React.useMemo(
    () => selectRosterRows({ agents: flatRows(agents, panel), expanded, finished }),
    [agents, panel, expanded, finished]
  );

  // Agents above, shells below. Active rows lead within each kind, with
  // spawn order preserved among rows that share a liveness state.
  const { agentRows, shellRows } = partitionRosterRows(selection.rows);
  const counts = rosterKindCounts(agents);
  const countLabels = rosterCountLabels(counts);
  const shellSection = shellSectionLabel(counts);

  const hasWorkflows = panel.workflows.length > 0;
  const delegateRows = React.useMemo(() => delegateRosterRows(delegates, finished), [delegates, finished]);
  const delegatePill = delegatePillLabel(delegates);
  if (!main && selection.rows.length === 0 && !hasWorkflows && delegateRows.length === 0) return null;

  const visuals = main ? mainRowVisuals(main) : null;
  // "Working" counts agents only: a running shell is named by its own section
  // and by the folded label, never blended into the fleet's number.
  const workingCount = counts.liveAgents;
  const showFooter =
    selection.hiddenCount > 0 || expanded || workingCount > 0 || Boolean(onCollapsedChange) || delegatePill !== null;
  const DelegateIcon = lineageIcon("delegate");

  return (
    <section
      aria-label="Agents"
      data-session-id={sessionId}
      className="mt-1 flex min-h-0 w-full flex-col bg-neutral-950 [container-type:inline-size]"
    >
      {/* Bounded twice: never more than 40% of the viewport, and never more
          than a dozen or so rows. The second bound is the mobile one — `vh` is the
          *layout* viewport, so with the soft keyboard up 40vh would be most of
          what the user can actually see. */}
      {collapsed ? null : (
      <div
        // A bar that takes room hangs outside the column, so the rows stay on the composer's edges.
        style={{ marginInlineEnd: -thinScrollbarWidth() }}
        className="ac-scroll-thin flex max-h-[min(40dvh,18rem)] min-h-0 flex-col gap-px overflow-y-auto overscroll-contain py-1 [scrollbar-gutter:stable] short:max-h-[min(30dvh,8rem)]"
      >
        {main && visuals ? (
          <RosterMainRow
            title={main.title ?? "main"}
            tone={visuals.tone}
            pulse={visuals.pulse}
            ping={visuals.ping}
            statusLabel={visuals.statusLabel}
            activityLabel={main.activityLabel}
            startedAt={main.turnStartedAt}
            endedAt={main.turnEndedAt ?? null}
            live={main.turnActive}
            metrics={mainRowMetrics(main)}
            // Clickable only while an agent is open: on the main view the row
            // is a status line, and a button that does nothing is worse.
            onOpen={activeAgentId !== null ? onOpenMain : undefined}
          />
        ) : null}

        {panel.workflows.map((group) => (
          <WorkflowGroup
            key={group.workflow.id}
            group={group}
            activeAgentId={activeAgentId}
            onOpenAgent={onOpenAgent}
            stopControl={taskStopControl(agents, group.workflow.id, { canStopTasks, stoppingTaskIds })}
            onStopTask={onStopTask}
          />
        ))}

        {agentRows.map((row) => (
          <AgentRosterRow
            key={row.agent.id}
            agent={row.agent}
            fading={row.fading}
            active={row.agent.id === activeAgentId}
            onOpen={onOpenAgent}
            stopControl={taskStopControl(agents, row.agent.id, { canStopTasks, stoppingTaskIds })}
            onStopTask={onStopTask}
          />
        ))}

        {delegateRows.length > 0 ? (
          <RosterSection
            data-roster-delegates="true"
            icon={<DelegateIcon size={13} />}
            title="Delegated chats"
            live={delegatePill?.live ? delegatePill.label : null}
          />
        ) : null}
        {delegateRows.map((row) => (
          <DelegateRosterRow key={row.view.ref.callId} view={row.view} fading={row.fading} />
        ))}

        {shellRows.length > 0 ? (
          <RosterSection
            data-roster-shells="true"
            icon={<Terminal size={13} />}
            title={shellSection.title}
            live={shellSection.detail}
          />
        ) : null}
        {shellRows.map((row) => (
          <BackgroundShellRow
            key={row.agent.id}
            agent={row.agent}
            fading={row.fading}
            active={row.agent.id === activeAgentId}
            onOpen={onOpenAgent}
            stopControl={taskStopControl(agents, row.agent.id, { canStopTasks, stoppingTaskIds })}
            onStopTask={onStopTask}
          />
        ))}
      </div>
      )}

      {showFooter ? (
        <footer className="flex h-7 min-w-0 shrink-0 items-center gap-1 px-3 text-xs text-neutral-400 coarse:h-10">
          {onCollapsedChange ? (
            <button
              type="button"
              onClick={() => onCollapsedChange(!collapsed)}
              aria-expanded={!collapsed}
              title={collapsed ? "Show the agents" : "Hide the agents"}
              className={cn(
                "ac-press inline-flex h-6 min-w-0 items-center gap-2.5 rounded-md px-1 coarse:h-10",
                "can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-200 focus:outline-none",
                "focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent"
              )}
            >
              <span aria-hidden className="flex w-4 shrink-0 justify-center">
                {/* Folded, the bars say work goes on behind the line. */}
                {collapsed && (countLabels.working || countLabels.running || delegatePill?.live) ? (
                  <ActivityPulse size={10} />
                ) : (
                  <ChevronDown size={14} className={cn("transition-transform duration-200 motion-reduce:transition-none", collapsed && "-rotate-90")} />
                )}
              </span>
              <span className="ac-tabular min-w-0 truncate whitespace-nowrap">
                {countLabels.agents ? (
                  <>
                    {countLabels.agents}
                    {countLabels.working ? <span className="text-neutral-200">, {countLabels.working}</span> : null}
                  </>
                ) : null}
                {countLabels.agents && countLabels.shells ? " · " : null}
                {countLabels.shells ? (
                  <>
                    {countLabels.shells}
                    {countLabels.running ? <span className="text-neutral-200">, {countLabels.running}</span> : null}
                  </>
                ) : null}
                {(countLabels.agents || countLabels.shells) && countLabels.drivers ? " · " : null}
                {countLabels.drivers}
                {!countLabels.agents && !countLabels.shells && !countLabels.drivers
                  ? collapsedRosterLabel(counts)
                  : null}
              </span>
            </button>
          ) : null}
          {!collapsed && (selection.hiddenCount > 0 || expanded) ? (
            <button
              type="button"
              onClick={() => onExpandedChange(!expanded)}
              aria-expanded={expanded}
              className={cn(
                "ac-press inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 coarse:h-10 coarse:px-2",
                "can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-200 focus:outline-none",
                "focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent"
              )}
            >
              {expanded ? (
                <ChevronUp size={13} aria-hidden />
              ) : (
                <ChevronDown size={13} aria-hidden />
              )}
              <span className="ac-tabular">
                {expanded ? "Show fewer" : `${selection.hiddenCount} more`}
              </span>
            </button>
          ) : null}
          <span className="ml-auto flex min-w-0 shrink-0 items-center gap-3 whitespace-nowrap pr-1 tabular-nums text-neutral-500">
            {delegatePill ? (
              <span
                data-delegate-pill="true"
                title={delegatePill.live ? "Delegated chats still working" : "Every delegated chat has finished"}
                className={cn(
                  "inline-flex items-center gap-1",
                  delegatePill.live ? "text-neutral-200" : "text-neutral-500"
                )}
              >
                <DelegateIcon size={12} aria-hidden />
                {delegatePill.label}
              </span>
            ) : null}
            {!onCollapsedChange && workingCount > 0 ? (
              <span className="inline-flex items-center gap-1.5 text-neutral-200">
                <ActivityPulse size={10} />
                {workingCount} working
              </span>
            ) : null}
            {panel.idleCount > 0 ? (
              <span>{panel.idleCount} idle</span>
            ) : null}
            {panel.totalTokens > 0 ? (
              <span className="hidden [@container(min-width:26rem)]:inline" title="Tokens used by every agent">{formatSubagentTokenCount(panel.totalTokens)} tok</span>
            ) : null}
          </span>
        </footer>
      ) : null}
    </section>
  );
}

export default AgentRoster;
