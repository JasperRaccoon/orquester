import type { AgentSessionEntry } from "../attention/agent-sessions";

/** One line of the sidebar's agents: a project's heading, or an agent (`alone`: with no heading, so its row names its project). */
export type AgentListItem =
  | { kind: "project"; key: string; entry: AgentSessionEntry }
  | { kind: "agent"; key: string; entry: AgentSessionEntry; alone: boolean };

export interface AgentList {
  /** Agents stopped on the user, the one waiting longest first. */
  waiting: AgentSessionEntry[];
  /** Every other agent in the order given, those sharing a project under its heading. */
  items: AgentListItem[];
}

/** Stopped until the user answers. A finished turn or a bell is news, not a stop. */
export function isWaitingOnUser({ session, activity }: AgentSessionEntry): boolean {
  return session.status !== "exited" && (activity?.attention === "needs-input" || activity?.state === "waiting");
}

/** What a waiting agent wants, in the fewest words. */
export function waitingReason({ session }: AgentSessionEntry): string {
  if (session.hasPendingApprovals) return "Needs approval";
  if (session.hasPendingUserInput) return "Has a question";
  return "Waiting for you";
}

/**
 * The agents as the sidebar lists them. `ordered` is the stable order (by
 * repo, then project, then tab), and it holds: finishing or starting to work
 * moves nothing. The one thing that lifts an agent out of its place is being
 * stopped on the user, and answering it puts it back. A project keeps its
 * heading meanwhile: one of its agents waiting changes no other row.
 */
export function agentList(ordered: readonly AgentSessionEntry[]): AgentList {
  const waiting = ordered
    .filter(isWaitingOnUser)
    .sort((a, b) => a.flaggedAt.localeCompare(b.flaggedAt));
  const inProject = new Map<string, number>();
  for (const { session } of ordered) inProject.set(session.projectPath, (inProject.get(session.projectPath) ?? 0) + 1);
  const items: AgentListItem[] = [];
  let project: string | null = null;
  for (const entry of ordered) {
    if (isWaitingOnUser(entry)) continue;
    const alone = inProject.get(entry.session.projectPath) === 1;
    if (!alone && entry.session.projectPath !== project) {
      project = entry.session.projectPath;
      items.push({ kind: "project", key: `project:${project}`, entry });
    }
    items.push({ kind: "agent", key: entry.session.id, entry, alone });
  }
  return { waiting, items };
}
