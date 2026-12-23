// Ported from T3 Code (MIT): apps/web/src/components/AgentsPanel.tsx:194-520

/**
 * Workflow groups and their phases (§7.6, "workflow groups with phases as T3
 * renders them").
 *
 * The rule that shapes all of it: **a run keeps its shape as it settles.** A
 * phase opens when it becomes active and stays open afterwards, and a live
 * workflow stays expanded once it finishes, so completion never yanks rows out
 * from under the user mid-read. Manual toggles stick until a later activation.
 * *T3: `AgentsPanel.tsx:311-317, 499-503`.*
 *
 * The phase headings are the arc — done, live, pending: each carries one
 * segment per member. A big run that has finished opens on them alone.
 *
 * Not ported as such: T3's read-only workflow-script viewer
 * (`AgentsPanel.tsx:263-306`), which fetches the script through an
 * orchestration RPC. Here the script is the coordinator's launch prompt, so
 * the workflow's name opens the coordinator's drill-in, which heads with it.
 *
 * Phase indices are compared, never counted from: Claude numbers them from 1,
 * older and synthetic payloads from 0.
 *
 * A live run carries its own Stop where the provider can stop one task
 * (`/task/stop`, `taskStopControl`): it stops the RUN — the provider runs a
 * workflow as one task — and leaves the turn and every other task running.
 * Its agents have none: they cannot be stopped one by one.
 */

import React from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { AgentPanelWorkflowGroup, RuntimeSubagent } from "@orquester/api/agent-chat";
import { cn } from "../../../lib/cn";
import { isTerminalSubagentStatus, type TaskStopControl } from "../../../lib/agent-chat/roster.logic";
import { ActivityPulse } from "../../ui/activity-pulse";
import { ChatIconButton } from "../primitives";
import { formatSubagentTokenCount } from "./format";
import { rosterRowTicks, rosterStatusVisual } from "./roster-rows";
import { workflowGroupSummary } from "./roster-summary";
import { AgentRosterRow } from "./AgentRosterRow";
import { ROSTER_ROW, ROSTER_ROW_BUTTON, RosterRowCells, RosterRowFrame, RosterStateMark } from "./RosterRow";
import { TaskStopButton, taskStop, type TaskStop } from "./TaskStopButton";

type Phase = AgentPanelWorkflowGroup["phases"][number];

function workflowIsLive(group: AgentPanelWorkflowGroup): boolean {
  return !isTerminalSubagentStatus(group.workflow.status);
}

function workflowLabel(workflow: RuntimeSubagent): string {
  return workflow.workflowName ?? workflow.title;
}

/** One segment per member, as the plan's progress draws its steps: settled, at work, broken, to come. */
function MemberSegments({ members }: { members: readonly RuntimeSubagent[] }): React.ReactElement {
  return (
    <span aria-hidden className="ml-auto flex min-w-0 max-w-[45%] flex-1 items-center justify-end gap-0.5">
      {members.map((member) => (
        <span
          key={member.id}
          className={cn(
            "h-1 w-2 min-w-0 shrink rounded-full transition-colors duration-200",
            member.status === "failed"
              ? "bg-danger"
              : isTerminalSubagentStatus(member.status)
                ? "bg-neutral-400"
                : rosterRowTicks(member.status)
                  ? "bg-accent"
                  : "bg-neutral-700"
          )}
        />
      ))}
    </span>
  );
}

/** A status as the state column draws it. */
function markOf(status: RuntimeSubagent["status"]): Pick<ReturnType<typeof rosterStatusVisual>, "tone" | "pulse"> {
  const { tone, pulse } = rosterStatusVisual(status);
  return { tone, pulse };
}

function PhaseSection({
  phase,
  defaultOpen,
  activeAgentId,
  onOpenAgent
}: {
  phase: Phase;
  defaultOpen: boolean;
  activeAgentId: string | null;
  onOpenAgent: (agentId: string) => void;
}): React.ReactElement {
  const [open, setOpen] = React.useState(defaultOpen || phase.state === "running");
  const previousState = React.useRef(phase.state);

  React.useEffect(() => {
    if (previousState.current !== "running" && phase.state === "running") setOpen(true);
    previousState.current = phase.state;
  }, [phase.state]);

  return (
    <div>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className={cn(
          "ac-press flex h-7 w-full min-w-0 items-center gap-2.5 rounded-lg px-4 text-left text-xs coarse:h-10",
          "can-hover:hover:bg-neutral-800/50",
          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
          phase.state === "running" ? "text-neutral-100" : phase.state === "done" ? "text-neutral-300" : "text-neutral-500"
        )}
      >
        <span aria-hidden className="flex w-4 shrink-0 justify-center text-neutral-500">
          <ChevronRight
            size={13}
            className={cn("transition-transform duration-200 motion-reduce:transition-none", open && "rotate-90")}
          />
        </span>
        <span className="min-w-0 truncate font-medium" title={phase.title}>{phase.title}</span>
        {phase.state === "running" ? <ActivityPulse size={9} /> : null}
        <span className="shrink-0 whitespace-nowrap tabular-nums text-neutral-500">
          {phase.state === "pending" && phase.members.length === 0
            ? "pending"
            : phase.state === "done"
              ? `${phase.settledCount} done`
              : `${phase.activeCount} active · ${phase.settledCount} done`}
        </span>
        {phase.members.length > 0 ? <MemberSegments members={phase.members} /> : null}
      </button>
      {open ? (
        <div className="flex flex-col gap-px pl-4">
          {phase.members.map((member) => (
            <AgentRosterRow
              key={member.id}
              agent={member}
              inPhase
              active={member.id === activeAgentId}
              onOpen={onOpenAgent}
            />
          ))}
        </div>
      ) : null}
    </div>
  );
}

/** A finished run of up to this many agents opens with every row in view. */
const SMALL_RUN = 6;

function ExpandedWorkflow({
  group,
  activeAgentId,
  onOpenAgent,
  onCollapse,
  stop
}: {
  group: AgentPanelWorkflowGroup;
  activeAgentId: string | null;
  onOpenAgent: (agentId: string) => void;
  onCollapse: () => void;
  stop: TaskStop | null;
}): React.ReactElement {
  const summary = workflowGroupSummary(group);
  const workflowActive = group.workflow.id === activeAgentId;
  return (
    <section className="flex flex-col gap-px">
      <div className="flex h-8 items-center gap-2.5 px-4 text-ui coarse:h-10">
        <span className="flex w-4 shrink-0 justify-center">
          <RosterStateMark {...markOf(group.workflow.status)} />
        </span>
        {/* The coordinator's drill-in: the script it runs, as its prompt. */}
        <button
          type="button"
          onClick={() => onOpenAgent(group.workflow.id)}
          title="Open the workflow and its script"
          className={cn(
            "ac-press min-w-0 truncate rounded text-left font-medium text-neutral-100 underline-offset-2 coarse:py-2",
            "can-hover:hover:underline focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
            workflowActive && "underline"
          )}
        >
          {workflowLabel(group.workflow)}
        </button>
        {/* Nothing to settle until the first member is reported: "0/0
            settled" said the run had none. */}
        {summary.agents > 0 ? (
          <span className="ml-auto shrink-0 whitespace-nowrap text-xs tabular-nums text-neutral-400">
            {summary.settled}/{summary.agents} settled
          </span>
        ) : null}
        {stop ? (
          <TaskStopButton
            label={workflowLabel(group.workflow)}
            title={`Stop ${workflowLabel(group.workflow)} and all of its agents`}
            stop={stop}
            className={cn(summary.agents === 0 && "ml-auto")}
          />
        ) : null}
        <ChatIconButton
          size="xs"
          label="Collapse workflow"
          onClick={onCollapse}
          className={cn("-mr-1.5", summary.agents === 0 && !stop && "ml-auto")}
        >
          <ChevronDown size={14} aria-hidden />
        </ChatIconButton>
      </div>
      {group.phases.map((phase) => (
        <PhaseSection
          key={phase.index}
          phase={phase}
          defaultOpen={!workflowIsLive(group) && summary.agents <= SMALL_RUN}
          activeAgentId={activeAgentId}
          onOpenAgent={onOpenAgent}
        />
      ))}
      {group.unphasedMembers.map((member) => (
        <AgentRosterRow
          key={member.id}
          agent={member}
          active={member.id === activeAgentId}
          onOpen={onOpenAgent}
        />
      ))}
      {/* No member reported yet — before the run's first progress snapshot,
          or a CLI that sends none: the coordinator stands for the run. */}
      {summary.agents === 0 ? (
        <AgentRosterRow
          agent={group.workflow}
          active={group.workflow.id === activeAgentId}
          onOpen={onOpenAgent}
        />
      ) : null}
    </section>
  );
}

function CollapsedWorkflow({
  group,
  onExpand,
  stop
}: {
  group: AgentPanelWorkflowGroup;
  onExpand: () => void;
  stop: TaskStop | null;
}): React.ReactElement {
  const { agents, failed, totalTokens } = workflowGroupSummary(group);
  const { workflow } = group;
  return (
    <section>
      {/* The Stop sits beside the expand button, never inside it: a button in a button. */}
      <RosterRowFrame
        label={workflowLabel(workflow)}
        title={`Stop ${workflowLabel(workflow)} and all of its agents`}
        stop={stop}
      >
        <button
          type="button"
          onClick={onExpand}
          aria-expanded={false}
          className={cn(ROSTER_ROW, ROSTER_ROW_BUTTON)}
        >
          <RosterRowCells
            mark={<RosterStateMark {...markOf(failed > 0 ? "failed" : workflow.status)} />}
            name={workflowLabel(workflow)}
            activity={
              <>
                {failed > 0 ? <span className="text-danger-300">{failed} failed · </span> : null}
                {agents > 0 ? `${agents} ${agents === 1 ? "agent" : "agents"}` : "Workflow"}
              </>
            }
            metrics={`${formatSubagentTokenCount(totalTokens)} tok`}
            startedAt={workflow.startedAt}
            endedAt={workflow.completedAt}
            live={rosterRowTicks(workflow.status)}
            stoppable={stop !== null}
          />
        </button>
      </RosterRowFrame>
    </section>
  );
}

interface WorkflowGroupProps {
  group: AgentPanelWorkflowGroup;
  activeAgentId?: string | null;
  onOpenAgent: (agentId: string) => void;
  /**
   * The run's Stop (`taskStopControl` of the coordinator): `"hidden"` — or
   * absent — shows none. `onStopTask` gets the coordinator's id.
   */
  stopControl?: TaskStopControl;
  onStopTask?: (taskId: string) => void;
}

/** A workflow's open state is presentation state, not a status derivative. */
export function WorkflowGroup({
  group,
  activeAgentId = null,
  onOpenAgent,
  stopControl = "hidden",
  onStopTask
}: WorkflowGroupProps): React.ReactElement {
  const [open, setOpen] = React.useState(() => workflowIsLive(group));
  const stop = taskStop(stopControl, group.workflow.id, onStopTask);
  return open ? (
    <ExpandedWorkflow
      group={group}
      activeAgentId={activeAgentId}
      onOpenAgent={onOpenAgent}
      onCollapse={() => setOpen(false)}
      stop={stop}
    />
  ) : (
    <CollapsedWorkflow group={group} onExpand={() => setOpen(true)} stop={stop} />
  );
}
