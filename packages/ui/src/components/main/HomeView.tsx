import React, { useEffect, useMemo, useState } from "react";
import { CircleX, Folder, FolderPlus, ListTodo, PanelLeftOpen, Plus, Search, ShieldCheck } from "lucide-react";
import type { RecentProjectSummary } from "@orquester/api";
import { isArchivedRecent, useAppStore, useCurrentContext } from "../../store/app";
import { getRegistryIcon } from "../../icons";
import { useApi } from "../../context/orquester-context";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import { cn } from "../../lib/cn";
import { noticeOnFailure } from "../../lib/launch-notice";
import { ensureProjectIndex, refreshProjectIndex, useProjectIndex } from "../../lib/project-index";
import { hasUnseenCompletion } from "../../lib/thread-visits";
import { useGateAttention } from "../../lib/workflows/gate-hooks";
import { relativeTime } from "../../lib/relative-time";
import { shortcutKeys } from "../agent-chat/primitives/shortcut";
import { focusAgentSession, useAgentSessions, verifiedAgentSessions, type AgentSessionEntry } from "../attention";
import { openCommandPalette } from "../command-palette";
import {
  SIDEBAR_OVERLAY_QUERY,
  showProjectsPanel,
  useSidebarCollapsed,
  useSidebarOverlayOpen,
  useSidebarView
} from "../sidebar/sidebar-view";
import { NewWorkspaceModal } from "../sidebar/NewWorkspaceModal";
import { ActivityPulse, AdaptiveMenu, Button, DropdownItem, DropdownLabel, Kbd, SkeletonRows } from "../ui";
import { lazyDialog, lazyNamed } from "../ui/lazy";
import { openGateRow } from "../workflows/gates/GateAttention";
import { openWorkflowRunInEditor } from "../workflows/runs/open-run";
import { useNow } from "../workflows/runs/shared";
import { useWorkflowAttention } from "../workflows/runs/WorkflowAttention";
import { EmptyState } from "./EmptyState";
import { MainRow, Section, ShowMore, VIEW_COLUMN } from "./parts";

// Loads with its first opening.
const NewProjectModal = lazyDialog(lazyNamed(() => import("../sidebar/NewProjectModal"), "NewProjectModal"));

/** Rows a list shows before "Show n more". */
const NOW_LIMIT = 6;
const RECENT_LIMIT = 8;

/** Something waiting for the user: an agent's chat, a workflow's decision or its failed run. */
interface WaitingItem {
  key: string;
  icon: React.ReactNode;
  title: string;
  state: string;
  tone: "warn" | "ok" | "danger";
  place: string;
  at: string;
  open: () => void;
}

/** What an agent wants, in its own row's words. */
function waitingState(entry: AgentSessionEntry): Pick<WaitingItem, "state" | "tone"> {
  if (entry.session.hasPendingApprovals) return { state: "Needs your approval", tone: "warn" };
  if (entry.session.hasPendingUserInput) return { state: "Asked you a question", tone: "warn" };
  if (entry.activity?.attention === "finished") return { state: "Finished", tone: "ok" };
  return { state: "Waiting for you", tone: "warn" };
}

const placeOf = (entry: AgentSessionEntry): string =>
  entry.project.workspace ? `${entry.project.workspace} / ${entry.project.name}` : entry.project.name;

/**
 * The agents of every project this client may show, split by what they want:
 * the ones calling for the user (one it already read is not) and the ones at
 * work. Only projects the index confirmed are listed (`verifiedAgentSessions`),
 * so the archived curtain holds here too.
 */
function useAgentsNow(): { waiting: AgentSessionEntry[]; working: AgentSessionEntry[] } {
  const api = useApi();
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const workspaces = useAppStore((s) => s.workspaces);
  const visits = useAppStore((s) => s.threadVisits);
  const derived = useAgentSessions();
  const index = useProjectIndex();

  // The sidebar keeps the index current while its panel is up; with it
  // collapsed nothing else asks, so a project the index does not know is
  // looked up from here.
  const cold = index === null;
  const unknown = useMemo(
    () =>
      index === null
        ? ""
        : Array.from(new Set(derived.map((entry) => entry.session.projectPath)))
            .filter((path) => !index.visible.has(path))
            .sort()
            .join("|"),
    [derived, index]
  );
  useEffect(() => {
    if (!connected || workspaces.length === 0) return undefined;
    if (cold) {
      void ensureProjectIndex(api, workspaces);
      return undefined;
    }
    if (unknown === "") return undefined;
    const controller = new AbortController();
    void refreshProjectIndex(api, workspaces, controller.signal);
    return () => controller.abort();
  }, [api, connected, workspaces, cold, unknown]);

  return useMemo(() => {
    const entries = verifiedAgentSessions(derived, index);
    return {
      waiting: entries.filter(
        (entry) =>
          entry.bucket === "attention" &&
          !(
            entry.activity?.attention === "finished" &&
            entry.session.kind === "agent-chat" &&
            !hasUnseenCompletion(entry.session.latestTurn?.completedAt, visits[entry.session.id])
          )
      ),
      working: entries.filter((entry) => entry.bucket === "active")
    };
  }, [derived, index, visits]);
}

/** The state of things in one line. */
function headline(waiting: number, working: number): string {
  const agents = `${working} agent${working === 1 ? "" : "s"}`;
  if (waiting > 0 && working > 0) return `${waiting} waiting for you, ${working} working`;
  if (waiting > 0) return waiting === 1 ? "One thing is waiting for you" : `${waiting} things are waiting for you`;
  if (working > 0) return `${agents} working`;
  return "Pick up where you left off";
}

/** Whether the desktop sidebar's projects panel is on screen; a phone's drawer never is. */
function useProjectsShown(): boolean {
  const isDesktop = useIsDesktop();
  // A landscape phone or a touch tablet starts it hidden (overlay mode), and a
  // docked one may have been collapsed or switched to another view.
  const overlay = useMediaQuery(SIDEBAR_OVERLAY_QUERY);
  const collapsed = useSidebarCollapsed();
  const overlayOpen = useSidebarOverlayOpen();
  const view = useSidebarView();
  return isDesktop && view === "projects" && (overlay ? overlayOpen : !collapsed);
}

const RecentProjectRow: React.FC<{
  project: RecentProjectSummary;
  now: number;
  waiting: boolean;
  working: number;
}> = ({ project, now, waiting, working }) => {
  const openRecentProject = useAppStore((s) => s.openRecentProject);
  const ago = relativeTime(project.lastInteractedAt, now);
  return (
    <MainRow
      onClick={() => void openRecentProject(project)}
      title={project.path}
      icon={<Folder size={16} aria-hidden />}
      label={project.name}
      detail={project.workspace}
      aside={
        <>
          {waiting ? (
            <span role="img" aria-label="Waiting for you" title="Waiting for you" className="h-[7px] w-[7px] shrink-0 rounded-full bg-warn" />
          ) : null}
          {working > 0 ? <ActivityPulse label={`${working} working`} /> : null}
          {ago}
        </>
      }
    />
  );
};

/**
 * The main area with no project open: what is waiting for the user and what is
 * running, across every project; the recent projects; and the quick ways in
 * (the palette, a new project). In a workspace's own context it also lists that
 * workspace's to-do lists.
 *
 * The recent-projects list is daemon-owned rather than per-browser, so the
 * desktop app and every remote client agree on it; it stays live through
 * `recentProjects.changed`. Archived entries are dropped: an archived project
 * is hidden from the sidebar and reachable only through the (optionally
 * password-gated) archived panel, so a recents row must not be a second,
 * ungated door into it.
 */
export const HomeView: React.FC = () => {
  const ctx = useCurrentContext();
  const workspace = ctx?.kind === "workspace" ? ctx.key : null;
  const recents = useAppStore((s) => s.recentProjects);
  const workspacesLoading = useAppStore((s) => s.workspacesLoading);
  const status = useAppStore((s) => s.connectionStatus);
  const setSidebarDrawer = useAppStore((s) => s.setSidebarDrawer);
  const isDesktop = useIsDesktop();
  const projectsShown = useProjectsShown();
  const now = useNow(false);

  const agents = useAgentsNow();
  const gates = useGateAttention();
  const failures = useWorkflowAttention();

  const projects = useMemo(() => recents.filter((r) => !isArchivedRecent(r)), [recents]);
  const waiting = useMemo<WaitingItem[]>(
    () => [
      ...gates.map(
        (gate): WaitingItem => ({
          key: `gate:${gate.key}`,
          icon: <ShieldCheck size={16} aria-hidden />,
          title: gate.question,
          state: "Needs your decision",
          tone: "warn",
          place: gate.projectName ? `${gate.workflowName} in ${gate.projectName}` : gate.workflowName,
          at: gate.openedAt,
          open: () => void openGateRow(gate)
        })
      ),
      ...agents.waiting.map(
        (entry): WaitingItem => ({
          key: entry.session.id,
          icon: getRegistryIcon(entry.session.kind, entry.session.refId, 16),
          title: entry.session.title,
          ...waitingState(entry),
          place: placeOf(entry),
          at: entry.flaggedAt,
          open: () => void focusAgentSession(entry)
        })
      ),
      ...failures.map(
        (failure): WaitingItem => ({
          key: `run:${failure.runId}`,
          icon: <CircleX size={16} aria-hidden />,
          title: failure.workflowName,
          state: "Workflow failed",
          tone: "danger",
          place: failure.detail,
          at: failure.at,
          open: () =>
            void openWorkflowRunInEditor({
              runId: failure.runId,
              workflowId: failure.workflowId,
              workflowName: failure.workflowName,
              ...(failure.projectPath ? { projectPath: failure.projectPath } : {})
            })
        })
      )
    ],
    [gates, agents.waiting, failures]
  );

  const [allWaiting, setAllWaiting] = useState(false);
  const [allWorking, setAllWorking] = useState(false);
  const [allRecent, setAllRecent] = useState(false);

  const browse = () => (isDesktop ? showProjectsPanel() : setSidebarDrawer(true));
  const connected = status === "connected";
  const nothing = projects.length === 0 && waiting.length === 0 && agents.working.length === 0 && workspace === null;

  if (nothing) {
    return <FirstScreen workspacesKnown={connected && !workspacesLoading} onBrowse={projectsShown ? null : browse} />;
  }

  const waitingPaths = new Set(agents.waiting.map((entry) => entry.session.projectPath));
  const workingIn = (path: string) => agents.working.filter((entry) => entry.session.projectPath === path).length;

  return (
    <div className="h-full overflow-y-auto overscroll-contain">
      <div className={VIEW_COLUMN}>
        <header className="space-y-4">
          <h1 className="text-title font-semibold tabular-nums text-neutral-50 sm:text-display">
            {headline(waiting.length, agents.working.length)}
          </h1>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => openCommandPalette()}
              className={cn(
                "flex h-10 min-w-0 flex-1 items-center gap-2.5 rounded-lg bg-neutral-900 px-3 text-left text-ui text-neutral-400",
                "transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 active:bg-neutral-800",
                "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
              )}
            >
              <Search size={15} className="shrink-0" aria-hidden />
              <span className="min-w-0 flex-1 truncate">Go to session or project</span>
              <span className="flex shrink-0 gap-1">
                {shortcutKeys("mod+k").map((key) => (
                  <Kbd key={key}>{key}</Kbd>
                ))}
              </span>
            </button>
            <NewProjectButton workspace={workspace} />
          </div>
        </header>

        {waiting.length > 0 ? (
          <Section title="Waiting for you" rows>
            {waiting.slice(0, allWaiting ? undefined : NOW_LIMIT).map((item) => (
              <MainRow
                key={item.key}
                onClick={item.open}
                title={`${item.title}: ${item.state}`}
                icon={item.icon}
                label={item.title}
                detail={
                  <>
                    <span className={item.tone === "warn" ? "text-warn" : item.tone === "danger" ? "text-danger" : "text-ok"}>
                      {item.state}
                    </span>
                    <span aria-hidden> · </span>
                    {item.place}
                  </>
                }
                aside={relativeTime(item.at, now)}
              />
            ))}
            <ShowMore count={allWaiting ? 0 : waiting.length - NOW_LIMIT} onClick={() => setAllWaiting(true)} />
          </Section>
        ) : null}

        {agents.working.length > 0 ? (
          <Section title="Working now" rows>
            {agents.working.slice(0, allWorking ? undefined : NOW_LIMIT).map((entry) => {
              const started = relativeTime(entry.session.latestTurn?.startedAt, now);
              return (
                <MainRow
                  key={entry.session.id}
                  onClick={() => void focusAgentSession(entry)}
                  title={entry.session.title}
                  icon={getRegistryIcon(entry.session.kind, entry.session.refId, 16)}
                  label={entry.session.title}
                  detail={placeOf(entry)}
                  aside={
                    <>
                      {started.endsWith(" ago") ? `for ${started.slice(0, -4)}` : null}
                      <ActivityPulse size={11} label="Working" />
                    </>
                  }
                />
              );
            })}
            <ShowMore count={allWorking ? 0 : agents.working.length - NOW_LIMIT} onClick={() => setAllWorking(true)} />
          </Section>
        ) : null}

        {workspace !== null ? <WorkspaceTodos workspace={workspace} /> : null}

        {projects.length > 0 ? (
          <Section
            title="Recent projects"
            action={
              projectsShown ? null : (
                <Button variant="ghost" size="sm" onClick={browse} className="-mr-2.5 coarse:-mr-3.5 text-neutral-400">
                  <PanelLeftOpen size={13} aria-hidden />
                  All projects
                </Button>
              )
            }
            rows
            className="sm:grid sm:grid-cols-2 sm:gap-x-3"
          >
            {projects.slice(0, allRecent ? undefined : RECENT_LIMIT).map((project) => (
              <RecentProjectRow
                key={project.path}
                project={project}
                now={now}
                waiting={waitingPaths.has(project.path)}
                working={workingIn(project.path)}
              />
            ))}
            <ShowMore count={allRecent ? 0 : projects.length - RECENT_LIMIT} onClick={() => setAllRecent(true)} />
          </Section>
        ) : null}
      </div>
    </div>
  );
};

/** A workspace's own to-do lists: the one kind of tab a workspace holds without a project. */
const WorkspaceTodos: React.FC<{ workspace: string }> = ({ workspace }) => {
  const todos = useAppStore((s) => s.todos);
  const openTodo = useAppStore((s) => s.openTodo);
  const createTodo = useAppStore((s) => s.createTodo);
  const lists = todos.filter((todo) => todo.scope === "workspace" && todo.refKey === workspace);
  return (
    <Section
      title={`To-do lists in ${workspace}`}
      action={
        <Button variant="ghost" size="sm" className="-mr-2.5 coarse:-mr-3.5 text-neutral-400" onClick={() => void noticeOnFailure(createTodo("workspace", workspace), "Could not create the to-do list")}>
          <Plus size={13} aria-hidden />
          New list
        </Button>
      }
      rows
      className="sm:grid sm:grid-cols-2 sm:gap-x-3"
    >
      {lists.length === 0 ? <p className="px-2.5 py-1.5 text-ui text-neutral-500">No lists yet.</p> : null}
      {lists.map((list) => (
        <MainRow key={list.id} onClick={() => openTodo(list)} title={list.name} icon={<ListTodo size={16} aria-hidden />} label={list.name} />
      ))}
    </Section>
  );
};

/**
 * "New project", in the open workspace, the only one, or the one picked from
 * the menu. The dialog creates in the store's current workspace, so another one
 * is opened first; Home stays up meanwhile (`MainView` shows it for a workspace
 * too), and with it the dialog.
 */
const NewProjectButton: React.FC<{ workspace?: string | null }> = ({ workspace = null }) => {
  const workspaces = useAppStore((s) => s.workspaces);
  const openWorkspace = useAppStore((s) => s.openWorkspace);
  const [dialog, setDialog] = useState<"project" | "workspace" | null>(null);
  const choices = useMemo(() => workspaces.filter((w) => !w.isArchived), [workspaces]);
  const only = workspace ?? (choices.length === 1 ? choices[0].name : null);

  const createIn = async (name: string) => {
    if (useAppStore.getState().currentWorkspace !== name) await openWorkspace(name);
    setDialog("project");
  };

  const look = cn(
    "inline-flex h-10 shrink-0 select-none items-center justify-center gap-2 rounded-lg bg-accent-solid px-4 text-ui font-medium text-accent-ink",
    "transition-colors duration-150 can-hover:hover:bg-accent-solid-hover"
  );
  const face = (
    <>
      <FolderPlus size={15} aria-hidden />
      New project
    </>
  );

  return (
    <>
      {choices.length > 1 && only === null ? (
        <AdaptiveMenu title="New project in" align="right" trigger={<span className={look}>{face}</span>}>
          <DropdownLabel>New project in</DropdownLabel>
          {choices.map((choice) => (
            <DropdownItem key={choice.name} icon={<Folder size={14} />} onClick={() => void createIn(choice.name)}>
              {choice.name}
            </DropdownItem>
          ))}
        </AdaptiveMenu>
      ) : (
        <button
          type="button"
          onClick={() => (only === null ? setDialog("workspace") : void createIn(only))}
          className={cn(
            look,
            "active:scale-[0.98] motion-reduce:active:scale-100",
            "focus:outline-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent"
          )}
        >
          {face}
        </button>
      )}
      <NewProjectModal open={dialog === "project"} onClose={() => setDialog(null)} />
      <NewWorkspaceModal open={dialog === "workspace"} onClose={() => setDialog(null)} />
    </>
  );
};

/** Nothing open, nothing recent, nothing running: the way to the first project, or back online. */
const FirstScreen: React.FC<{
  /** The connected daemon's workspaces are loaded: an empty list means there are none. */
  workspacesKnown: boolean;
  /** Shows the projects panel; null while it is on screen. */
  onBrowse: (() => void) | null;
}> = ({ workspacesKnown, onBrowse }) => {
  const status = useAppStore((s) => s.connectionStatus);
  const attempt = useAppStore((s) => s.reconnectAttempt);
  const authPrompt = useAppStore((s) => s.authPrompt);
  const authRequired = useAppStore((s) => s.authRequired);
  const connectionId = useAppStore((s) => s.activeConnectionId);
  const connection = useAppStore((s) => s.connections.find((c) => c.id === s.activeConnectionId));
  const connect = useAppStore((s) => s.connect);
  const hasWorkspaces = useAppStore((s) => s.workspaces.some((w) => !w.isArchived));
  const [creating, setCreating] = useState(false);

  // The sign-in has the screen: nothing behind it competes.
  if (authPrompt) return null;

  if (status === "error" || status === "disconnected") {
    const name = connection?.name ?? "the server";
    return authRequired && connectionId ? (
      <EmptyState
        mascot="asleep"
        title="You are signed out"
        description={`Sign in to ${name} to see your projects and agents.`}
        action={<Button onClick={() => useAppStore.setState({ authPrompt: { connectionId } })}>Sign in</Button>}
      />
    ) : (
      <EmptyState
        mascot="alert"
        title={`Can't reach ${name}`}
        description="Your agents keep running there. This page picks up where it was once it answers."
        action={<Button onClick={() => void connect()}>Try again</Button>}
      />
    );
  }

  if (!workspacesKnown) {
    return attempt > 0 ? null : (
      <div className={VIEW_COLUMN}>
        <SkeletonRows rows={5} label="Loading your projects" />
      </div>
    );
  }

  return (
    <>
      {hasWorkspaces ? (
        <EmptyState
          mascot="idle"
          title="What are we building?"
          description="Open a project, or make a new one, and put an agent to work in it."
          action={
            <>
              <NewProjectButton />
              {onBrowse ? (
                <Button variant="outline" className="h-10 rounded-lg px-4" onClick={onBrowse}>
                  <PanelLeftOpen size={14} aria-hidden />
                  Browse workspaces
                </Button>
              ) : null}
            </>
          }
        />
      ) : (
        <EmptyState
          mascot="idle"
          title="Welcome to Orquester"
          description="A workspace is a folder that holds your projects. Make one, then add a project to put agents to work."
          action={<Button onClick={() => setCreating(true)}>Create a workspace</Button>}
        />
      )}
      <NewWorkspaceModal open={creating} onClose={() => setCreating(false)} />
    </>
  );
};
