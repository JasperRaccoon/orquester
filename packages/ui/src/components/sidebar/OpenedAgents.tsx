import React, { useEffect, useMemo, useState } from "react";
import { Box, Dot, Workflow as WorkflowIcon, X } from "lucide-react";
import { cn } from "../../lib/cn";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { ContextMenu } from "../ui/context-menu";
import { Skeleton } from "../ui/skeleton";
import {
  resolveSidebarThreadStatus,
  shouldRecedeSidebarThread
} from "../../lib/agent-chat/status.logic";
import { getRegistryIcon } from "../../icons";
import { useApi } from "../../context/orquester-context";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import {
  cachedProjectIndex,
  ensureProjectIndex,
  refreshProjectIndex,
  useProjectIndex
} from "../../lib/project-index";
import { agentRepo, groupAgentSessionsByRepo } from "../../lib/opened-agents";
import { useRepoIdentities, useRepoIdentity } from "../../lib/repo-identities/hooks";
import { formatAgo } from "../../lib/workflows/format";
import { dismissWorkflowAttention } from "../../lib/workflows/notifications";
import { useGateAttention } from "../../lib/workflows/gate-hooks";
import { RepoIcon } from "../repo/RepoIcon";
import { serverViewOpen, useAppStore, useThreadUnread } from "../../store/app";
import { useWorkflowAttention } from "../workflows/runs/WorkflowAttention";
import { openWorkflowRunInEditor } from "../workflows/runs/open-run";
import { openGateRow } from "../workflows/gates/GateAttention";
import { useNow } from "../workflows/runs/shared";
import {
  focusAgentSession,
  useAgentSessions,
  verifiedAgentSessions,
  type AgentSessionEntry
} from "../attention";
import { agentList, waitingReason } from "./agent-list.logic";
import {
  Count,
  ROW,
  ROW_BUTTON,
  ROW_ICON,
  ROW_IDLE,
  ROW_SELECTED,
  ROW_TRAILING,
  RowAction,
  RowActions,
  SectionHeader
} from "./parts";
import { Unfold } from "./unfold";
import { useFlipList } from "./use-flip-list";
import { LineageMark } from "../agent-chat/LineageMark";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import { AgentCardBoxBadge, AgentCardBoxBanner } from "../boxes/surfaces/BoxBadge";

const projectPathLabel = ({ project }: AgentSessionEntry) =>
  `${project.workspace ? `${project.workspace} / ` : ""}${project.name}`;

type AgentRepo = { repoKey: string; label: string | undefined } | null;

/**
 * A line of text with an aside after it: the text is cut short only when it
 * does not fit alone, and the aside shows whole or not at all (it wraps out of
 * the one line there is).
 */
const WholeOrNot: React.FC<{ aside?: string | undefined; className?: string; children: React.ReactNode }> = ({ aside, className, children }) => (
  <span className="flex h-4 min-w-0 flex-1 flex-wrap gap-x-1.5 overflow-hidden">
    <span className={cn("max-w-full truncate", className)}>{children}</span>
    {aside ? <span className="max-w-full truncate text-neutral-500">{aside}</span> : null}
  </span>
);

/** A project by name, its repo's own icon first when it was given one, its workspace after when agents run in several. */
const ProjectName: React.FC<{ entry: AgentSessionEntry; repo: AgentRepo; showWorkspace: boolean }> = ({
  entry,
  repo,
  showWorkspace
}) => {
  const hasIcon = useRepoIdentity(repo?.repoKey)?.icon !== undefined;
  return (
    <span className="flex min-w-0 flex-1 items-center gap-1.5" title={projectPathLabel(entry)}>
      {repo && hasIcon && (
        <span className="flex shrink-0" title={repo.label}>
          <RepoIcon repoKey={repo.repoKey} size={14} />
        </span>
      )}
      <WholeOrNot aside={showWorkspace ? entry.project.workspace : undefined} className="text-neutral-400">{entry.project.name}</WholeOrNot>
    </span>
  );
};

/**
 * One agent: its icon and title, its state at the end of the row. Without its
 * project's heading over it (`named`), a second line names the project; one
 * that waits on the user (`waiting`) says there what it wants.
 *
 * Rows **recede** when they want nothing from you (§7.7): a quieter title,
 * never a faded row — what it says stays readable. The rule itself lives in
 * `status.logic.ts` (*T3: `Sidebar.logic.ts:820-833`*); this supplies its
 * three inputs. `isUnread` is the per-device "finished since you last looked"
 * signal, which keeps a settled agent loud until it has been read — the
 * daemon's `needsAttentionAt` still drives the status dot, and this refines
 * that rather than replacing it.
 */
const AgentRow: React.FC<{
  entry: AgentSessionEntry;
  parentTitle?: string | undefined;
  waiting?: boolean;
  /** Its project, for a row that has to say it itself. */
  named?: { repo: AgentRepo; showWorkspace: boolean } | undefined;
}> = ({ entry, parentTitle, waiting = false, named }) => {
  const { session } = entry;
  const markTabUnread = useAppStore((s) => s.markTabUnread);
  const unread = useThreadUnread(session.id);
  const activeInProject = useAppStore((s) => s.activeTabByProject[session.projectPath] === session.id);
  const inOpenProject = useAppStore((s) => s.currentProject?.path === session.projectPath);
  const serverViewShowing = useAppStore(serverViewOpen);
  const onScreen = activeInProject && inOpenProject && !serverViewShowing;
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // Right-click, or a long press on a touch screen (iOS fires no `contextmenu`).
  const press = useLongPress((point) => setMenu(point));
  // boxes: a heading carries the badge and the destroyed banner for its rows (§8.10, §9.3).
  const boxView = useProjectBox(entry.project.path, entry.project.box);

  const recede =
    !waiting &&
    (session.status === "exited" ||
      (session.kind === "agent-chat" &&
        shouldRecedeSidebarThread({
          status: resolveSidebarThreadStatus(session),
          isUnread: unread,
          isSelected: activeInProject
        })));

  // Offered only where there is a turn to have missed — the same rule the tab
  // strip's menu uses.
  const canMarkUnread = session.kind === "agent-chat" && Boolean(session.latestTurn?.completedAt);

  return (
    <>
      <div data-flip={session.id} className={cn(ROW, LONG_PRESS_SURFACE, onScreen ? ROW_SELECTED : ROW_IDLE)} {...(canMarkUnread ? press : {})}>
        <button
          type="button"
          onClick={() => focusAgentSession(entry)}
          aria-current={onScreen ? "page" : undefined}
          className={cn(ROW_BUTTON, "py-1.5 coarse:min-h-11", named && "items-start")}
        >
          <span className={cn(ROW_ICON, "text-neutral-400", recede && !onScreen && "opacity-70")}>
            {getRegistryIcon(session.kind, session.refId, 15)}
          </span>
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="flex min-w-0 items-center gap-1">
              {/* A fork or a delegated task (spec 2026-10-14 §6), titled with its parent. */}
              <LineageMark lineage={session.lineage} parentTitle={parentTitle} />
              <span
                className={cn(
                  "min-w-0 truncate transition-colors duration-150",
                  onScreen || unread ? "font-medium text-neutral-50" : recede ? "text-neutral-400 can-hover:group-hover:text-neutral-200" : "text-neutral-100"
                )}
                title={`${session.title}\n${projectPathLabel(entry)}`}
              >
                {session.title}
              </span>
            </span>
            {named && (
              <span className="flex min-w-0 items-center gap-1.5 text-xs text-neutral-500">
                {waiting && <span className="shrink-0 text-warn">{waitingReason(entry)}</span>}
                <ProjectName entry={entry} showWorkspace={named.showWorkspace && !waiting} repo={named.repo} />
                {boxView ? <AgentCardBoxBadge view={boxView} /> : null}
              </span>
            )}
            {named && boxView ? <AgentCardBoxBanner view={boxView} /> : null}
          </span>
          <span className="flex h-5 shrink-0 items-center gap-1.5">
            <LimitedMarker session={session} />
            {unread && entry.activity?.attention !== "finished" && (
              <span
                role="img"
                aria-label="Unread"
                title="Finished since you last looked"
                className="h-1.5 w-1.5 shrink-0 rounded-full bg-neutral-200"
              />
            )}
            <SessionStatusDot
              sessionId={session.id}
              status={session.status}
              backgroundLiveness={session.backgroundLiveness}
              goal={session.goal}
              unread={unread}
            />
          </span>
        </button>
      </div>
      {/* Beside the row: a press in the menu must not bubble into the row's own press. */}
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={[
            {
              label: "Mark unread",
              icon: <Dot size={13} />,
              onClick: () => markTabUnread(session.id)
            }
          ]}
          onClose={() => setMenu(null)}
          title={session.title}
        />
      )}
    </>
  );
};

/** The project over the agents that share it: said once, instead of under each of them. */
const ProjectHeading: React.FC<{
  entry: AgentSessionEntry;
  /** The project's remote repo (spec 2026-10-18 §5): its icon leads the line. */
  repo: AgentRepo;
  /** Agents run in more than one workspace: name this one's. */
  showWorkspace: boolean;
  first: boolean;
}> = ({ entry, repo, showWorkspace, first }) => {
  // boxes: the project's box badge, and the destroyed banner (§8.10, §9.3).
  const boxView = useProjectBox(entry.project.path, entry.project.box);
  return (
    <div data-flip={`project:${entry.session.projectPath}`} className={cn("relative px-2 pb-0.5", first ? "pt-0.5" : "pt-2.5")}>
      <div className="flex min-w-0 items-center gap-2.5 text-xs text-neutral-500">
        <span className={ROW_ICON} title={repo?.label}>
          {repo ? <RepoIcon repoKey={repo.repoKey} size={16} /> : <Box size={14} aria-hidden />}
        </span>
        <ProjectName entry={entry} repo={null} showWorkspace={showWorkspace} />
        {boxView ? <AgentCardBoxBadge view={boxView} /> : null}
      </div>
      {boxView ? <AgentCardBoxBanner view={boxView} /> : null}
    </div>
  );
};

/** The one project every listed agent runs in, at the end of the section's title row. */
const OnlyProject: React.FC<{ entry: AgentSessionEntry; repo: AgentRepo }> = ({ entry, repo }) => (
  <span className="flex min-w-0 items-center gap-1.5 pr-1 text-xs text-neutral-500 coarse:pr-2" title={projectPathLabel(entry)}>
    {repo ? <RepoIcon repoKey={repo.repoKey} size={14} /> : null}
    <span className="min-w-0 truncate">{entry.project.name}</span>
  </span>
);

/** A workflow that wants the user: a gate to decide (spec 2026-11-10 §6.4) or a failed run (workflows spec §5.11). */
const WorkflowRow: React.FC<{
  flip: string;
  name: string;
  detail: string;
  detailClassName: string;
  projectName?: string | undefined;
  age: string;
  label: string;
  onOpen: () => void;
  onDismiss?: () => void;
}> = ({ flip, name, detail, detailClassName, projectName, age, label, onOpen, onDismiss }) => (
  <div data-flip={flip} className={cn(ROW, ROW_IDLE)}>
    <button
      type="button"
      onClick={onOpen}
      aria-label={label}
      title={`${name}\n${detail}${projectName ? `\n${projectName}` : ""}`}
      className={cn(ROW_BUTTON, "items-start py-1.5 coarse:min-h-11", onDismiss && "can-hover:group-hover:pr-8")}
    >
      <span aria-hidden className={cn(ROW_ICON, "text-neutral-400")}>
        <WorkflowIcon size={15} />
      </span>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="flex min-w-0 items-baseline gap-2">
          <span className="min-w-0 flex-1 truncate text-neutral-100">{name}</span>
          {age ? <span className={cn("shrink-0 text-micro text-neutral-500", onDismiss && ROW_TRAILING)}>{age}</span> : null}
        </span>
        <span className="flex text-xs">
          <WholeOrNot aside={projectName} className={detailClassName}>
            {detail}
          </WholeOrNot>
        </span>
      </span>
    </button>
    {onDismiss && (
      <RowActions>
        <RowAction label={`Dismiss ${name}`} onClick={onDismiss}>
          <X size={14} aria-hidden />
        </RowAction>
      </RowActions>
    )}
  </div>
);

const projectNameOf = (path: string | undefined) => path?.replace(/\/+$/, "").split("/").pop() || undefined;

/**
 * The sidebar's agents: first **Needs you** — everything stopped on the user,
 * in one list: workflow gates, agents with a question or an approval, failed
 * runs — then **Opened agents**, every other agent session of every workspace
 * under its project, in a stable order (by the git repo its project belongs
 * to, every checkout of one remote side by side). Activity never reshuffles
 * that order; an agent leaves it only while it waits on the user, and travels
 * there and back (`useFlipList`).
 *
 * `Ctrl+Shift+A` walks the bucket-derived Needs-Attention list (see
 * GlobalShortcutListener) — display order doesn't change it.
 */
export const OpenedAgents: React.FC = () => {
  const api = useApi();
  const workspaces = useAppStore((s) => s.workspaces);
  const workspacesLoading = useAppStore((s) => s.workspacesLoading);
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const connecting = useAppStore((s) => s.connectionStatus === "connecting");
  const derived = useAgentSessions();
  const index = useProjectIndex();
  const identities = useRepoIdentities();
  const failures = useWorkflowAttention();
  const gates = useGateAttention();
  const now = useNow(false);

  const entries = useMemo(() => verifiedAgentSessions(derived, index), [derived, index]);

  // Re-verify the archived curtain whenever the session list changes shape
  // or the *workspace list* changes (`wsKey` — membership or archive flags).
  // The workspaces key is load-bearing at boot: the
  // mount fetch runs against a still-empty workspace list and publishes an
  // empty index, and without this dep nothing would ever re-verify it — the
  // section sat on "No agent sessions" until something forced a refresh. A cold
  // cache goes through `ensure` so this dedupes with the command palette /
  // cycle shortcut instead of racing them.
  const pathsKey = useMemo(
    () =>
      Array.from(new Set(derived.map((entry) => entry.session.projectPath)))
        .sort()
        .join("|"),
    [derived]
  );
  const wsKey = useMemo(
    () => workspaces.map((w) => `${w.name}:${w.isArchived ? 1 : 0}`).join("|"),
    [workspaces]
  );
  useEffect(() => {
    if (cachedProjectIndex() === null) {
      void ensureProjectIndex(api, useAppStore.getState().workspaces);
      return;
    }
    const controller = new AbortController();
    void refreshProjectIndex(api, useAppStore.getState().workspaces, controller.signal);
    return () => controller.abort();
  }, [api, pathsKey, wsKey]);

  // Invalidation (archive/restore, disconnect) nulls the cache out-of-band;
  // refetch so the section doesn't sit on "Loading…" until something changes.
  useEffect(() => {
    if (index === null) {
      void ensureProjectIndex(api, useAppStore.getState().workspaces);
    }
  }, [api, index]);

  const { waiting, items } = useMemo(
    () => agentList(index === null ? [] : groupAgentSessionsByRepo(entries, index).flatMap((group) => group.items)),
    [entries, index]
  );
  // A child row's parent title, from every agent the section knows (spec 2026-10-14 §6).
  const titleById = useMemo(
    () => new Map(entries.map((entry) => [entry.session.id, entry.session.title])),
    [entries]
  );
  const parentTitle = ({ session }: AgentSessionEntry) =>
    session.lineage ? titleById.get(session.lineage.parentThreadId) : undefined;
  // Every agent in one project: the section's own title names it, and the list needs no heading.
  const heading = items.find((item) => item.kind === "project");
  const headingBox = useProjectBox(heading?.entry.project.path, heading?.entry.project.box);
  const only =
    heading && !headingBox && entries.every((entry) => entry.session.projectPath === heading.entry.session.projectPath)
      ? heading.entry
      : null;
  const showWorkspace = new Set(entries.map((entry) => entry.project.workspace)).size > 1;

  const needsYou = gates.length + waiting.length + failures.length;
  const listed = entries.length - waiting.length;
  // An index built before the workspace list loaded is empty-but-resolved —
  // that's "still loading", not "no sessions".
  const loading = (connected || connecting) && (index === null || (entries.length === 0 && (workspacesLoading || connecting)));
  const list = useFlipList<HTMLDivElement>();
  const repoOf = (entry: AgentSessionEntry): AgentRepo => (index === null ? null : agentRepo(entry, index, identities));

  // Signed out or offline with nothing known: the workspaces below say why.
  if (!connected && !connecting && entries.length === 0 && needsYou === 0) return null;

  return (
    <section aria-label="Opened agents">
      {/* Always open: what it gives is a height that moves, so the tree below glides as agents come and go. */}
      <Unfold open>
        <div ref={list} className="relative space-y-px">
          {/* One array: a row that changes group keeps its element, and the focus in it. */}
          {[
            needsYou > 0 && (
              <div key="needs-you" data-flip="needs-you">
                <SectionHeader
                  title="Needs you"
                  count={
                    <Count className="font-medium text-warn" title="Ctrl+Shift+A goes through the agents needing attention">
                      {needsYou}
                    </Count>
                  }
                />
              </div>
            ),
            ...gates.map((row) => {
              const age = formatAgo(row.openedAt, now);
              return (
                <WorkflowRow
                  key={row.key}
                  flip={row.key}
                  name={row.workflowName}
                  detail={row.question}
                  detailClassName="text-warn"
                  projectName={row.projectName}
                  age={age}
                  label={`${row.workflowName} needs your decision: ${row.question}${row.projectName ? `, in ${row.projectName}` : ""}${age ? `, asked ${age}` : ""}`}
                  onOpen={() => void openGateRow(row)}
                />
              );
            }),
            ...waiting.map((entry) => (
              <AgentRow key={entry.session.id} entry={entry} parentTitle={parentTitle(entry)} waiting named={{ repo: null, showWorkspace }} />
            )),
            ...failures.map((run) => (
              <WorkflowRow
                key={run.runId}
                flip={run.runId}
                name={run.workflowName}
                detail={run.detail}
                detailClassName="text-danger"
                projectName={projectNameOf(run.projectPath)}
                age={formatAgo(run.at, now)}
                label={`${run.workflowName} failed: ${run.detail}`}
                onOpen={() =>
                  void openWorkflowRunInEditor({
                    runId: run.runId,
                    workflowId: run.workflowId,
                    workflowName: run.workflowName,
                    ...(run.projectPath ? { projectPath: run.projectPath } : {})
                  })
                }
                onDismiss={() => dismissWorkflowAttention(run.runId)}
              />
            )),
            (listed > 0 || (waiting.length === 0 && (connected || connecting))) && (
              <div key="opened" data-flip="opened" className={cn(needsYou > 0 && "pt-4")}>
                <SectionHeader title="Opened agents" count={listed > 0 ? <Count>{listed}</Count> : null}>
                  {only && <OnlyProject entry={only} repo={repoOf(only)} />}
                </SectionHeader>
              </div>
            ),
            ...items.map((item, at) =>
              item.kind === "project" ? (
                only === null && (
                  <ProjectHeading
                    key={item.key}
                    entry={item.entry}
                    repo={repoOf(item.entry)}
                    showWorkspace={showWorkspace}
                    first={at === 0}
                  />
                )
              ) : (
                <AgentRow
                  key={item.key}
                  entry={item.entry}
                  parentTitle={parentTitle(item.entry)}
                  named={item.alone ? { repo: repoOf(item.entry), showWorkspace } : undefined}
                />
              )
            )
          ]}
        </div>

        {loading ? (
          <div role="status" aria-label="Loading agents" className="animate-pulse space-y-1 px-2 py-1 motion-reduce:animate-none">
            {["w-3/5", "w-4/5", "w-1/2"].map((width) => (
              <div key={width} className="flex h-7 items-center gap-2.5">
                <Skeleton className="h-4 w-4 shrink-0" />
                <Skeleton className={width} />
              </div>
            ))}
          </div>
        ) : entries.length === 0 && connected ? (
          <p className="px-2 pb-1 pt-0.5 text-xs text-neutral-500">
            {index?.incomplete
              ? "No agents in the workspaces that loaded."
              : "None yet. Open a project below and start a chat."}
          </p>
        ) : null}
      </Unfold>
    </section>
  );
};
