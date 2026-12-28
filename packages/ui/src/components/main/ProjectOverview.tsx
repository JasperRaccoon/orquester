import React from "react";
import { FolderTree, GitBranch, Globe, ListTodo, Monitor, PenTool } from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID, RUNTIME_MODE_LABELS, SYSTEM_ACCOUNT_ID, type AgentConversationSummary, type RegistryEntry } from "@orquester/api";
import { CHROMIUM_FAMILY_IDS } from "@orquester/registry";
import { getRegistryIcon } from "../../icons";
import { useProjectBox } from "../boxes/surfaces/box-data";
import { boxShellChoices, newTabMenuGates } from "../boxes/surfaces/box-surfaces.logic";
import { browserMenuEntry } from "../browser/browser-tab.logic";
import { parseTodoMarkdown } from "../todo/todo-markdown";
import { useRegistry } from "../../hooks";
import { useAppStore } from "../../store/app";
import { launchWithNotice, noticeOnFailure } from "../../lib/launch-notice";
import { relativeTime } from "../../lib/relative-time";
import { resumeAccountId } from "../../lib/resume-account";
import { canOpenChat, isResumableByInstalledAgent } from "../../lib/session-kind";
import { runtimeModeForAgent } from "../../lib/chat-prefs";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { resolveLaunchModel } from "../../lib/launch-models";
import { useProviderSnapshot } from "../../lib/agent-chat/hooks";
import { cn } from "../../lib/cn";
import { Button } from "../ui/button";
import { SkeletonRows } from "../ui/skeleton";
import { MainRow, Section, ShowMore, VIEW_COLUMN } from "./parts";

/**
 * The model a launch from this surface uses.
 *
 * **A launch must always name a model**: the host refuses an empty
 * `modelSelection.model` at thread creation, so the client resolves the
 * default from its catalogue.
 *
 * Its own hook per row because `useProviderSnapshot` is keyed by registry id
 * and a row knows only its own.
 */
function useLaunchModel(refId: string): string | null {
  const snapshot = useProviderSnapshot(refId);
  const preferred = useAppStore((s) => s.preferredModelByAgent[refId]);
  return resolveLaunchModel({ snapshot, preferred });
}

/**
 * One agent, one click to a new chat with its default model and nothing else
 * pinned (the account is the "+" menu's choice; the composer changes the rest).
 * Its second line says what the click launches with. `lead` is the project's
 * usual agent: a larger card with the page's one filled button on it.
 */
const StartChat: React.FC<{ agent: RegistryEntry; lead?: boolean }> = ({ agent, lead = false }) => {
  const openTab = useAppStore((s) => s.openTab);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const model = useLaunchModel(agent.id);
  const snapshot = useProviderSnapshot(agent.id);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);
  const [starting, setStarting] = React.useState(false);
  const mode = runtimeModeForAgent(chatPrefs, agent.id);
  const known = snapshot?.models.find((entry) => entry.slug === model);
  const modelName = known?.shortName ?? known?.name ?? model;
  const launchesWith = [modelName, RUNTIME_MODE_LABELS[mode]].filter(Boolean).join(" · ");

  const start = () => {
    if (!model) {
      setNotice({
        title: agent.name,
        message: "Still loading this agent's models. Try again in a moment."
      });
      return;
    }
    setStarting(true);
    const opened = openTab({
      kind: "agent-chat",
      refId: agent.id,
      title: agent.name,
      // The host requires a model by name: this agent's own default.
      chat: { modelSelection: launchSelectionFor(agent.id, model), runtimeMode: mode }
    });
    launchWithNotice(opened, agent.name);
    void opened.catch(() => undefined).finally(() => setStarting(false));
  };

  return (
    <button
      type="button"
      onClick={start}
      disabled={starting}
      aria-busy={starting || undefined}
      title={[`New ${agent.name} chat`, launchesWith].join(": ")}
      className={cn(
        "group flex min-w-0 items-center gap-3 text-left transition-colors duration-150",
        "bg-neutral-900 can-hover:hover:bg-neutral-800/80 active:bg-neutral-800",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:pointer-events-none",
        lead ? "col-span-full rounded-xl p-3 pl-4 sm:gap-4" : "rounded-lg px-3 py-2.5"
      )}
    >
      <span className="flex shrink-0 items-center justify-center">{getRegistryIcon("agent", agent.id, lead ? 28 : 18)}</span>
      <span className="min-w-0 flex-1">
        <span className={cn("block truncate font-medium text-neutral-100", lead ? "text-read" : "text-ui")}>{agent.name}</span>
        <span className="block truncate text-xs text-neutral-400">{lead ? launchesWith : modelName}</span>
      </span>
      {lead ? (
        <span
          aria-hidden
          className="flex h-9 shrink-0 items-center rounded-md bg-accent-solid px-4 text-ui font-medium text-accent-ink transition-colors duration-150 can-hover:group-hover:bg-accent-solid-hover coarse:h-10"
        >
          {starting ? "Starting…" : "New chat"}
        </span>
      ) : starting ? (
        <span className="shrink-0 text-xs text-neutral-400">Starting…</span>
      ) : null}
    </button>
  );
};

/** One past conversation, one click from being picked up again. */
const ResumeRow: React.FC<{
  conversation: AgentConversationSummary;
  agentName: string;
  /** Called once the resumed tab has been requested (the empty chat closes itself). */
  onPicked?: () => void;
}> = ({ conversation, agentName, onPicked }) => {
  const openTab = useAppStore((s) => s.openTab);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const refId = conversation.agentRefId;
  const preferredAccount = useAppStore((s) => {
    const preferred = s.preferredAccountByAgent[refId];
    if (preferred === undefined || preferred === SYSTEM_ACCOUNT_ID || s.agentAccounts === null) return preferred;
    // A remembered account that was deleted since is no choice any more: the daemon refuses it.
    return s.agentAccounts.accounts.some((account) => account.id === preferred && account.agent === refId) ? preferred : undefined;
  });
  const model = useLaunchModel(refId);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);

  const resume = () => {
    if (!model) {
      setNotice({
        title: agentName,
        message: "Still loading this agent's models. Try again in a moment."
      });
      return;
    }
    // Identity matters on a resume: the transcript only exists inside one HOME.
    // Prefer the home the daemon read the row out of; otherwise fall back to the
    // same per-agent account the "+" menu would launch with (a bare launch would
    // take the daemon default instead, which may be a different home).
    const accountId = resumeAccountId(conversation, preferredAccount);
    const opened = openTab({
        kind: "agent-chat",
        refId,
        // The tab reads as the thread it continues, not as the agent.
        title: conversation.title || agentName,
        accountId,
        chat: {
          accountId,
          modelSelection: launchSelectionFor(refId, model),
          runtimeMode: runtimeModeForAgent(chatPrefs, refId),
          resume: { home: conversation.home ?? "system", conversationId: conversation.id }
        }
      });
    launchWithNotice(opened, agentName);
    // Only after the resumed tab is active, or the project overview flashes between the
    // two; and only when a tab did open: a refused or duplicate launch keeps this one.
    if (onPicked) void opened.then((session) => session && onPicked(), () => undefined);
  };

  const preview = conversation.preview?.trim();
  return (
    <MainRow
      onClick={resume}
      title={preview || conversation.title}
      icon={getRegistryIcon("agent", conversation.agentRefId, 16)}
      label={conversation.title || "Untitled conversation"}
      detail={preview && preview !== conversation.title ? `${agentName} · ${preview}` : agentName}
      aside={relativeTime(conversation.updatedAt)}
    />
  );
};

/**
 * The resumable-conversation list, shared with an empty chat tab
 * (`EmptyThreadPanel`). `onPicked` fires once the resumed tab is open; the
 * empty chat uses it to close itself.
 */
export const RecentConversationsList: React.FC<{
  projectPath: string;
  onPicked?: () => void;
  /** Rendered when the scan finds nothing resumable. */
  empty?: React.ReactNode;
  /** Only conversations this adapter can resume (a Claude tab lists Claude's). */
  adapter?: NonNullable<RegistryEntry["chat"]>["adapter"];
  /** Newest-first cap; absent means every row. */
  limit?: number;
}> = ({ projectPath, onPicked, empty, adapter, limit }) => {
  const registry = useRegistry();
  const loadAgentConversations = useAppStore((s) => s.loadAgentConversations);
  const cached = useAppStore((s) => s.agentConversationsByProject[projectPath]);
  const missing = cached === undefined;

  // Re-run whenever the cache is MISSING, not only on mount: every session
  // open/close in the project drops the key (so a fresh transcript shows up),
  // and a list that only loaded once then sat on its skeleton forever —
  // switching between empty chat tabs is exactly that sequence.
  React.useEffect(() => {
    if (missing) void loadAgentConversations(projectPath);
  }, [projectPath, missing, loadAgentConversations]);

  // Client-side paging over the scan: `limit` rows first, "load more" appends
  // another page. Reset when the project or the provider filter changes.
  const [shown, setShown] = React.useState(limit ?? Number.POSITIVE_INFINITY);
  React.useEffect(() => {
    setShown(limit ?? Number.POSITIVE_INFINITY);
  }, [projectPath, adapter, limit]);

  const agents = registry.agents;
  const resumable = React.useMemo(() => {
    const byId = new Map<string, RegistryEntry>(agents.map((a) => [a.id, a]));
    return (cached ?? []).filter((c) => {
      if (!isResumableByInstalledAgent(c, byId)) return false;
      return adapter === undefined || byId.get(c.agentRefId)?.chat?.adapter === adapter;
    });
  }, [cached, agents, adapter]);
  const visible = resumable.slice(0, shown);
  const hidden = resumable.length - visible.length;
  const agentName = (refId: string) => agents.find((a) => a.id === refId)?.name ?? refId;

  return (
    <div className="min-w-0">
      {cached === undefined && <SkeletonRows rows={4} label="Loading conversations" />}
      {cached !== undefined && resumable.length === 0 ? empty ?? null : null}
      {visible.map((conversation) => (
        <ResumeRow
          key={`${conversation.agentRefId}:${conversation.id}`}
          conversation={conversation}
          agentName={agentName(conversation.agentRefId)}
          onPicked={onPicked}
        />
      ))}
      {limit !== undefined ? <ShowMore count={Math.min(hidden, limit)} onClick={() => setShown((count) => count + limit)} /> : null}
    </div>
  );
};

/** One of the project's other tools, open in a click. */
const ToolButton: React.FC<{ icon: React.ReactNode; label: string; note?: string; title?: string; onClick: () => void }> = ({
  icon,
  label,
  note,
  title,
  onClick
}) => (
  <button
    type="button"
    onClick={onClick}
    title={title}
    className={cn(
      "flex h-8 min-w-0 max-w-full items-center gap-2 rounded-md bg-neutral-900 px-3 text-ui text-neutral-200 transition-colors duration-150",
      "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50 active:bg-neutral-800",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10"
    )}
  >
    <span className="flex shrink-0 text-neutral-400">{icon}</span>
    <span className="min-w-0 truncate">{label}</span>
    {note ? <span className="shrink-0 text-xs tabular-nums text-neutral-500">{note}</span> : null}
  </button>
);

/**
 * The rest of the "+" menu, at hand: a terminal, files, git and whatever else
 * this project and this connection can open (the same gates as `NewTabMenu`),
 * then the project's to-do lists with what is left in each.
 */
const ProjectTools: React.FC<{ projectPath: string }> = ({ projectPath }) => {
  const registry = useRegistry();
  const api = useAppStore((s) => s.api);
  const openTab = useAppStore((s) => s.openTab);
  const openFileBrowser = useAppStore((s) => s.openFileBrowser);
  const openGit = useAppStore((s) => s.openGit);
  const openBrowser = useAppStore((s) => s.openBrowser);
  const openLaunchDialog = useAppStore((s) => s.openLaunchDialog);
  const desktopReady = useAppStore((s) => s.desktopHost?.available === true);
  const createTodo = useAppStore((s) => s.createTodo);
  const openTodo = useAppStore((s) => s.openTodo);
  const createWhiteboard = useAppStore((s) => s.createWhiteboard);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));
  const todos = useAppStore((s) => s.todos);
  const box = useProjectBox(projectPath);
  const gates = newTabMenuGates(box?.info);
  const shell = boxShellChoices(
    registry.shells.filter((entry) => entry.enabled),
    box?.info.kind ?? null
  )[0];
  const browser = browserMenuEntry({
    hasChannel: !!api?.browserChannel(),
    hostChromium: registry.browsers.some((entry) => entry.enabled && CHROMIUM_FAMILY_IDS.has(entry.id)),
    boxKind: box?.info.kind ?? null
  });
  const desktops = gates.showDesktops && (desktopReady || gates.desktopsInVm) && !!api && api.desktopSocketUrl("/") !== null;
  const lists = React.useMemo(
    () =>
      todos
        .filter((todo) => todo.scope === "project" && todo.refKey === projectPath)
        .map((todo) => ({ todo, left: parseTodoMarkdown(todo.body).filter((item) => !item.checked).length })),
    [todos, projectPath]
  );

  return (
    <Section title="Open a tool" className="flex flex-wrap gap-1.5">
      {shell ? (
        <ToolButton
          icon={getRegistryIcon("shell", shell.id, 14)}
          label="Terminal"
          title={shell.name}
          onClick={() => launchWithNotice(openTab({ kind: "shell", refId: shell.id, title: shell.name }), shell.name)}
        />
      ) : null}
      <ToolButton icon={<FolderTree size={14} aria-hidden />} label="Files" onClick={openFileBrowser} />
      <ToolButton icon={<GitBranch size={14} aria-hidden />} label="Git" onClick={openGit} />
      {browser.kind === "open" ? (
        <ToolButton icon={<Globe size={14} aria-hidden />} label="Browser" onClick={() => void openBrowser()} />
      ) : null}
      {desktops ? (
        <ToolButton
          icon={<Monitor size={14} aria-hidden />}
          label="Desktop"
          onClick={() => openLaunchDialog({ projectPath, targetDesktopId: null })}
        />
      ) : null}
      {whiteboardsOn ? (
        <ToolButton
          icon={<PenTool size={14} aria-hidden />}
          label="Whiteboard"
          title="New whiteboard"
          onClick={() => void createWhiteboard()}
        />
      ) : null}
      {lists.length === 0 ? (
        <ToolButton
          icon={<ListTodo size={14} aria-hidden />}
          label="To-do list"
          title="New to-do list"
          onClick={() => void noticeOnFailure(createTodo("project", projectPath, "to-dos"), "Could not create the to-do list")}
        />
      ) : (
        lists.map(({ todo, left }) => (
          <ToolButton
            key={todo.id}
            icon={<ListTodo size={14} aria-hidden />}
            label={todo.name}
            note={left > 0 ? `${left} left` : undefined}
            title={`Open ${todo.name}`}
            onClick={() => openTodo(todo)}
          />
        ))
      )}
    </Section>
  );
};

/** Newest conversations the overview lists before "Show n more". */
const OVERVIEW_LIMIT = 10;

/**
 * A project with no tab open: start a chat (the agent used last, large; the
 * others beside it), open one of the project's tools, or pick a past
 * conversation up again.
 */
export const ProjectOverview: React.FC<{ projectPath: string }> = ({ projectPath }) => {
  const registry = useRegistry();
  const box = useProjectBox(projectPath);
  // Agent tabs are chat only, so this lists exactly the installed
  // entries an adapter can drive — a detect-only row has no launch path left.
  const agents = registry.agents.filter((a) =>
    a.enabled && canOpenChat(a.id) && !(box && a.chat?.adapter === "antigravity")
  );

  // The agent of the newest conversation this client already knows: this
  // project's when its list is cached, else any project's open chats. Read once
  // per project — a card that changed places when the scan answers would take a
  // click meant for another.
  const [usual, setUsual] = React.useState<{ projectPath: string; refId: string | null } | null>(null);
  if (usual?.projectPath !== projectPath) {
    const { agentConversationsByProject, sessions } = useAppStore.getState();
    const newestChat = sessions
      .filter((session) => session.kind === "agent-chat")
      .reduce<(typeof sessions)[number] | null>((at, s) => (at && at.createdAt >= s.createdAt ? at : s), null);
    setUsual({
      projectPath,
      refId: agentConversationsByProject[projectPath]?.[0]?.agentRefId ?? newestChat?.refId ?? null
    });
  }
  const lead = agents.find((agent) => agent.id === usual?.refId) ?? agents[0];
  const others = agents.filter((agent) => agent !== lead);
  const name = projectPath.split(/[\\/]/).filter(Boolean).at(-1) ?? projectPath;

  return (
    <div className="h-full overflow-y-auto overscroll-contain">
      <div className={VIEW_COLUMN}>
        <section aria-label="Start a chat">
          <h1 className="mb-4 text-title font-semibold text-neutral-50 [overflow-wrap:anywhere] sm:text-display short:mb-2">
            What&apos;s next in {name}?
          </h1>
          {lead ? (
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-[repeat(auto-fit,minmax(10rem,1fr))]">
              <StartChat agent={lead} lead />
              {others.map((agent) => (
                <StartChat key={agent.id} agent={agent} />
              ))}
            </div>
          ) : (
            <NoAgents />
          )}
        </section>

        <ProjectTools projectPath={projectPath} />

        <Section title="Pick up a conversation" rows>
          <RecentConversationsList
            projectPath={projectPath}
            limit={OVERVIEW_LIMIT}
            empty={
              <p className="px-2.5 py-1.5 text-ui text-neutral-500">
                None yet. Every chat you have in this project stays here, ready to resume.
              </p>
            }
          />
        </Section>
      </div>
    </div>
  );
};

/** No installed agent can chat: the way to install one. */
const NoAgents: React.FC = () => {
  const openSettings = useAppStore((s) => s.openSettings);
  const loaded = useAppStore((s) => s.registry.agents.length > 0);
  if (!loaded) return <SkeletonRows rows={2} label="Loading agents" />;
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl bg-neutral-900 p-4">
      <p className="min-w-0 flex-[1_1_14rem] text-ui text-neutral-300">
        No agent is installed on this server yet. Install Claude Code, Codex or another one to start chatting.
      </p>
      <Button onClick={() => openSettings("agents")}>Install an agent</Button>
    </div>
  );
};
