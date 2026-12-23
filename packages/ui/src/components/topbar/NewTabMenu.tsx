import React from "react";
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  FolderTree,
  GitBranch,
  Globe,
  History,
  ListTodo,
  LoaderCircle,
  Monitor,
  PenTool,
  Plus,
  SlidersHorizontal
} from "lucide-react";
import {
  EXCALIDRAW_PLUGIN_ID,
  type FsEntry,
  RUNTIME_MODES,
  SYSTEM_ACCOUNT_ID,
  type CreateAgentChatSessionFields,
  type DesktopHostStatus,
  type RegistryEntry
} from "@orquester/api";
import { CHROMIUM_FAMILY_IDS } from "@orquester/registry";
import { browserMenuEntry } from "../browser/browser-tab.logic";
import {
  AdaptiveMenu,
  DropdownEmpty,
  DropdownItem,
  DropdownLabel,
  DropdownSeparator,
  IconButton
} from "../ui";
import { getRegistryIcon } from "../../icons";
import { useRegistry } from "../../hooks";
import { useAppStore, useCurrentContext } from "../../store/app";
import { cn } from "../../lib/cn";
import { shortAccountLabel } from "../../lib/account-label";
import { relativeTime } from "../../lib/relative-time";
import { launchWithNotice } from "../../lib/launch-notice";
import { resumeAccountId } from "../../lib/resume-account";
import { canOpenChat, isResumableByAgent } from "../../lib/session-kind";
import {
  RUNTIME_MODE_HINTS,
  RUNTIME_MODE_LABELS,
  runtimeModeForAgent
} from "../../lib/chat-prefs";
import { useProviderSnapshot } from "../../lib/agent-chat/hooks";
import { launchModelList, resolveLaunchModel } from "../../lib/launch-models";
import { copyText } from "../../lib/clipboard";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { isWhiteboardFile, whiteboardTitle, whiteboardsDirOf } from "../../lib/whiteboard";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import {
  BOX_MANAGED_ACCOUNTS_NOTE,
  boxAccountOptions,
  boxShellChoices,
  launchAccountFor,
  newTabMenuGates,
  vmDesktopNote
} from "../boxes/surfaces/box-surfaces.logic";

/** Past conversations listed inline per agent before the "…and N more" cutoff. */
const MAX_INLINE_CONVERSATIONS = 10;

/**
 * Inline "resume a past conversation" section for one agent row.
 *
 * Deliberately an inline expand rather than a hover flyout: the "+" menu renders
 * as a bottom sheet on mobile, where a nested submenu has nowhere to go, and the
 * row already expands inline for its account/model chips — so one pattern serves
 * both viewports. The (slow-ish) scan is only kicked off when the section is
 * actually opened, and the store caches it per project for the other agents'
 * sections.
 */
const ResumeSection: React.FC<{
  agent: RegistryEntry;
  projectPath: string;
  /** The exact account the row's own click would launch with — a resume must
   *  run under the same identity, or the agent looks for the conversation in
   *  the wrong home and finds nothing. */
  accountId?: string;
  /** The row's own launch block; the picked conversation becomes its cursor. */
  chat: CreateAgentChatSessionFields;
}> = ({ agent, projectPath, accountId, chat }) => {
  const loadAgentConversations = useAppStore((s) => s.loadAgentConversations);
  const cached = useAppStore((s) => s.agentConversationsByProject[projectPath]);
  const openTab = useAppStore((s) => s.openTab);
  const [expanded, setExpanded] = React.useState(false);

  React.useEffect(() => {
    if (expanded) {
      void loadAgentConversations(projectPath);
    }
  }, [expanded, projectPath, loadAgentConversations]);

  // `undefined` (key absent) is "not fetched yet"; `[]` is "fetched, none".
  // Chat resumes under the conversation's own HOME instead of going through the
  // launcher's `resumeArgs` (§5.3).
  const mine = cached?.filter((c) => isResumableByAgent(c, agent.id));
  const shown = mine?.slice(0, MAX_INLINE_CONVERSATIONS) ?? [];
  const hidden = (mine?.length ?? 0) - shown.length;

  return (
    <>
      <div className="mb-1 ml-8 mr-2">
        <button
          type="button"
          onClick={(event) => {
            event.stopPropagation();
            setExpanded((v) => !v);
          }}
          className="flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-200 coarse:py-2 coarse:text-xs"
          aria-expanded={expanded}
        >
          {expanded ? <ChevronDown size={11} /> : <ChevronRight size={11} />}
          <History size={11} />
          Resume a conversation
        </button>
      </div>
      {expanded && (
        <div className="mb-1.5 ml-6 mr-1">
          {cached === undefined && (
            <div className="flex items-center gap-2 px-2 py-1.5 text-xs text-neutral-600">
              <LoaderCircle size={12} className="animate-spin" /> Loading…
            </div>
          )}
          {cached !== undefined && shown.length === 0 && (
            <DropdownEmpty>No past conversations</DropdownEmpty>
          )}
          {shown.map((conversation) => (
            <DropdownItem
              key={conversation.id}
              className="text-[12px]"
              title={`${conversation.title}${
                conversation.preview ? `\n${conversation.preview}` : ""
              }`}
              onClick={() =>
                launchWithNotice(
                  openTab({
                    kind: "agent-chat",
                    refId: agent.id,
                    // Seeded from the conversation the user picked, so the tab
                    // reads as the thread it continues rather than "Claude Code".
                    title: conversation.title || agent.name,
                    // account-attributed rows force their home (only it sees
                    // the transcript); system rows honor the selected chip —
                    // every managed home symlinks back to the system history.
                    accountId: resumeAccountId(conversation, accountId),
                    chat: {
                      ...chat,
                      accountId: resumeAccountId(conversation, accountId),
                      resume: {
                        home: conversation.home ?? "system",
                        conversationId: conversation.id
                      }
                    }
                  }),
                  agent.name
                )
              }
            >
              <span className="flex min-w-0 items-baseline gap-2">
                <span className="min-w-0 flex-1 truncate">{conversation.title || "Untitled conversation"}</span>
                <span className="shrink-0 text-[10px] text-neutral-600">
                  {relativeTime(conversation.updatedAt)}
                </span>
              </span>
            </DropdownItem>
          ))}
          {hidden > 0 && (
            <div className="px-2 py-1 text-[11px] text-neutral-600">…and {hidden} more</div>
          )}
        </div>
      )}
    </>
  );
};

/**
 * One installed-agent row in the "+" menu. Clicking the row launches the agent
 * under the account and model selected below. When the agent has ≥1 managed
 * account for its family it renders a row of account chips (System + managed
 * accounts). Both choices are remembered per launcher id (client-local) so
 * opening several tabs doesn't re-prompt. "System" carries the SYSTEM_ACCOUNT_ID
 * sentinel (not an omitted value) so it forces the host identity over any
 * per-agent default.
 */
const AgentRow: React.FC<{ agent: RegistryEntry; projectPath?: string; inBox?: boolean }> = ({
  agent,
  projectPath,
  inBox = false
}) => {
  const openTab = useAppStore((s) => s.openTab);
  const agentAccounts = useAppStore((s) => s.agentAccounts);
  const preferred = useAppStore((s) => s.preferredAccountByAgent[agent.id]);
  const setPreferredAccount = useAppStore((s) => s.setPreferredAccount);
  const preferredModel = useAppStore((s) => s.preferredModelByAgent[agent.id]);
  const setPreferredModel = useAppStore((s) => s.setPreferredModel);
  const launchSelectionFor = useAppStore((s) => s.launchSelectionFor);
  const setNotice = useAppStore((s) => s.setNotice);
  const chatPrefs = useAppStore((s) => s.chatPrefs);
  const setPreferredRuntimeMode = useAppStore((s) => s.setPreferredRuntimeMode);
  // The adapter's live catalog, once the host has published one. `null` until
  // then, which is exactly the state a fresh daemon is in — the row degrades to
  // "launch with the provider's own default model" rather than blocking.
  const providerSnapshot = useProviderSnapshot(agent.id);

  const managed = (agentAccounts?.accounts ?? []).filter((a) => a.agent === agent.id);

  // boxes: a chat in a box project runs under a managed account only (spec 2026-10-19
  // §17.16) — no System chip, and the first managed account when the wanted one is System.
  const options = boxAccountOptions(
    [
      { id: SYSTEM_ACCOUNT_ID, label: "System" },
      ...managed.map((a) => ({ id: a.id, label: shortAccountLabel(a.label) }))
    ],
    inBox
  );
  const fallback = agentAccounts?.defaults[agent.id as "claude" | "codex" | "grok"] ?? SYSTEM_ACCOUNT_ID;
  const wanted = preferred ?? fallback;
  const launchAccount = launchAccountFor(options, wanted, inBox);
  const selectedAccount = launchAccount ?? SYSTEM_ACCOUNT_ID;

  // The models come from the adapter's own catalog once the host has published
  // a snapshot.
  const catalogModelsForAgent = React.useMemo(
    () => (providerSnapshot?.models ?? []).filter((m) => !m.isLegacy),
    [providerSnapshot]
  );
  // The catalogue resolves the selection, and it is NEVER empty when a
  // catalogue exists — the host rejects a blank model at thread creation.
  const selectedModel =
    resolveLaunchModel({
      snapshot: catalogModelsForAgent.length ? { models: catalogModelsForAgent } : null,
      preferred: preferredModel
    }) ?? undefined;
  // A catalogue of 378 models is not a picker: show a short, stable subset and
  // put the rest behind a search rather than rendering the whole wall.
  const [modelQuery, setModelQuery] = React.useState("");
  const catalogList = React.useMemo(
    () =>
      launchModelList({
        models: catalogModelsForAgent,
        selected: selectedModel ?? null,
        query: modelQuery
      }),
    [catalogModelsForAgent, selectedModel, modelQuery]
  );
  // Chips are offered wherever there is more than one thing to pick.
  const showModelChips = catalogModelsForAgent.length > 1;
  const runtimeMode = runtimeModeForAgent(chatPrefs, agent.id);
  // The launch options are folded away by default (T3's "+" is one row per
  // agent; its pickers live in the composer). One muted line says what a
  // click will launch with — account · mode · model — and opens the pickers
  // for the one thing the composer cannot change afterwards, the account.
  const [optionsOpen, setOptionsOpen] = React.useState(false);
  const selectedModelLabel = selectedModel
    ? (catalogModelsForAgent.find((m) => m.slug === selectedModel)?.shortName ??
      catalogModelsForAgent.find((m) => m.slug === selectedModel)?.name ??
      selectedModel)
    : null;

  // The §6.1 launch block, shared by the row's own click and its resume rows so
  // a resumed thread starts under exactly the settings the row advertises.
  //
  // `modelSelection.model` is REQUIRED by the host — a blank is refused at
  // thread creation — so a row with no resolvable model does not post a launch
  // it knows will fail; `launchModel` being null is what disables it.
  const launchModel = selectedModel ?? null;
  const chatFields: CreateAgentChatSessionFields | null = launchModel
    ? {
        accountId: selectedAccount,
        modelSelection: launchSelectionFor(agent.id, launchModel),
        runtimeMode
      }
    : null;

  return (
    <>
      <DropdownItem
        icon={
          <span className="flex h-4 w-4 items-center justify-center">
            {getRegistryIcon("agent", agent.id, 14)}
          </span>
        }
        onClick={() => {
          // boxes: nothing to launch a box chat with until a managed account exists.
          if (launchAccount === null) {
            setNotice({
              title: agent.name,
              message: `${BOX_MANAGED_ACCOUNTS_NOTE}: add a ${agent.name} account in Settings → Agents to start one here.`
            });
            return;
          }
          if (!chatFields) {
            // The catalogue has not arrived, so there is no model to name and
            // the host would refuse the create. Say that instead of firing a
            // request that comes back as "modelSelection.model is required".
            setNotice({
              title: agent.name,
              message: "Still loading this agent's models — try again in a moment."
            });
            return;
          }
          launchWithNotice(
            // Agent tabs are chat only (§1): the terminal launch path for agents
            // is gone, and a row without an adapter is never rendered.
            openTab({
              kind: "agent-chat",
              refId: agent.id,
              title: agent.name,
              accountId: selectedAccount,
              chat: chatFields
            }),
            agent.name
          );
        }}
      >
        {agent.name}
      </DropdownItem>
      <button
        type="button"
        aria-expanded={optionsOpen}
        onClick={(event) => {
          event.stopPropagation();
          setOptionsOpen((open) => !open);
        }}
        className="mb-1 ml-8 mr-2 flex max-w-[calc(100%-2.5rem)] items-center gap-1 rounded px-1 py-0.5 text-left text-[11px] text-neutral-500 transition-colors hover:bg-neutral-800/60 hover:text-neutral-300 coarse:py-2 coarse:text-xs"
        title={optionsOpen ? "Hide launch options" : "Launch options"}
      >
        <SlidersHorizontal size={11} className="shrink-0" aria-hidden />
        <span className="min-w-0 truncate">
          {[
            managed.length > 0
              ? (options.find((o) => o.id === selectedAccount)?.label ?? "System")
              : inBox
                ? "No managed account"
                : null,
            RUNTIME_MODE_LABELS[runtimeMode],
            selectedModelLabel
          ]
            .filter((part): part is string => Boolean(part))
            .join(" · ")}
        </span>
        <ChevronDown
          size={11}
          className={cn("shrink-0 transition-transform", optionsOpen && "rotate-180")}
          aria-hidden
        />
      </button>
      {optionsOpen && showModelChips ? (
        <div
          className="mb-1.5 ml-8 mr-2 flex flex-col gap-1"
          onClick={(event) => event.stopPropagation()}
        >
          {/* A catalogue is not a picker: OpenCode reports 378 models, and
              rendering them inline made this menu a multi-screen wall that
              every open paid for. Search appears only once there is more than
              a screenful to search. */}
          {catalogList.searchable ? (
            <input
              type="search"
              value={modelQuery}
              onChange={(event) => setModelQuery(event.target.value)}
              placeholder="Search models…"
              aria-label={`Search ${agent.name} models`}
              className="h-6 w-full rounded bg-neutral-900 px-1.5 text-[11px] text-neutral-200 outline-none ring-1 ring-neutral-700 placeholder:text-neutral-600 focus:ring-neutral-500 coarse:h-9 max-sm:text-base"
            />
          ) : null}
          <div className="flex flex-wrap gap-1">
            {catalogList.shown.map((choice) => (
              <button
                key={choice.slug}
                type="button"
                onClick={() => setPreferredModel(agent.id, choice.slug)}
                className={cn(
                  "max-w-full truncate rounded px-1.5 py-0.5 text-[11px] transition-colors coarse:px-2.5 coarse:py-1.5 coarse:text-xs",
                  choice.slug === selectedModel
                    ? "bg-warn-500/15 text-warn-300 ring-1 ring-warn-500/40"
                    : "bg-neutral-800 text-neutral-400 ring-1 ring-transparent hover:bg-neutral-700 hover:text-neutral-200"
                )}
                // The friendly name reads on the chip; the slug is what the
                // launch actually sends, so it stays available on hover.
                title={choice.provider ? `${choice.slug} · ${choice.provider}` : choice.slug}
              >
                {choice.label}
              </button>
            ))}
            {catalogList.hidden > 0 ? (
              <span className="px-1 py-0.5 text-[11px] text-neutral-600">
                …and {catalogList.hidden} more
              </span>
            ) : null}
          </div>
        </div>
      ) : null}
      {/* Permission mode (§4.4). Every provider expresses it as launch
          configuration, so it is picked BEFORE the session exists; changing it
          later restarts the session, which the composer's own chip owns. */}
      {optionsOpen ? (
      <div
        className="mb-1.5 ml-8 mr-2 flex flex-wrap gap-1"
        onClick={(event) => event.stopPropagation()}
      >
        {RUNTIME_MODES.map((mode) => (
          <button
            key={mode}
            type="button"
            onClick={() => setPreferredRuntimeMode(agent.id, mode)}
            className={cn(
              "max-w-full truncate rounded px-1.5 py-0.5 text-[11px] transition-colors coarse:px-2.5 coarse:py-1.5 coarse:text-xs",
              mode === runtimeMode
                ? mode === "full-access"
                  ? "bg-danger-500/15 text-danger-300 ring-1 ring-danger-500/40"
                  : "bg-neutral-700 text-neutral-100 ring-1 ring-neutral-500"
                : "bg-neutral-800 text-neutral-400 ring-1 ring-transparent hover:bg-neutral-700 hover:text-neutral-200"
            )}
            title={RUNTIME_MODE_HINTS[mode]}
          >
            {RUNTIME_MODE_LABELS[mode]}
          </button>
        ))}
      </div>
      ) : null}
      {optionsOpen && managed.length > 0 ? (
        <div
          className="mb-1.5 ml-8 mr-2 flex flex-wrap gap-1"
          onClick={(event) => event.stopPropagation()}
        >
          {options.map((o) => (
            <button
              key={o.id}
              type="button"
              onClick={() => setPreferredAccount(agent.id, o.id)}
              className={cn(
                "max-w-full truncate rounded px-1.5 py-0.5 text-[11px] transition-colors coarse:px-2.5 coarse:py-1.5 coarse:text-xs",
                o.id === selectedAccount
                  ? "bg-info-500/15 text-info-300 ring-1 ring-info-500/40"
                  : "bg-neutral-800 text-neutral-400 ring-1 ring-transparent hover:bg-neutral-700 hover:text-neutral-200"
              )}
              title={o.label}
            >
              {o.label}
            </button>
          ))}
        </div>
      ) : null}
      {/* boxes: why the System chip is missing. */}
      {optionsOpen && inBox ? (
        <p
          className="mb-1.5 ml-8 mr-2 text-[11px] text-neutral-500"
          title="The System account's login lives on this host and cannot be lent to a VM"
        >
          {BOX_MANAGED_ACCOUNTS_NOTE}
        </p>
      ) : null}
      {/* Last, below the chips it inherits: resume is a second action on the row,
          not something that changes how the row itself launches. Offered inside
          a project (conversations are scoped to one); the per-agent gate is now
          "this entry has an adapter", which the row's own existence already
          guarantees — chat resumes under the conversation's HOME rather than
          through the launcher's `resumeArgs` (§5.3). */}
      {/* No resolvable model means no launch block, so the resume rows have
          nothing to start either — hidden rather than offered and refused. */}
      {projectPath && chatFields && launchAccount !== null ? (
        <ResumeSection
          agent={agent}
          projectPath={projectPath}
          accountId={selectedAccount}
          chat={chatFields}
        />
      ) : null}
    </>
  );
};

/**
 * The desktop entries (spec §10.2): "New desktop…" and one "Open app in" row
 * per running desktop of the project, each opening the launch dialog. Offered
 * only over HTTP (desktops stream over WebSockets) on a host that has the
 * prerequisites; otherwise a hint says which of the two is missing, with a
 * button that installs the host's missing packages when the daemon can run
 * apt-get as root (else the command to copy).
 *
 * boxes: in a Linux VM project (`inVm`) the desktops run in the VM: the
 * prerequisites are the VM's (missing packages are installed when a desktop
 * opens), so the entries are always offered, with a note saying so.
 */
const DesktopEntries: React.FC<{ projectPath: string; inVm?: boolean }> = ({ projectPath, inVm = false }) => {
  const api = useAppStore((s) => s.api);
  const host = useAppStore((s) => s.desktopHost);
  const desktops = useAppStore((s) => s.desktops);
  const openLaunchDialog = useAppStore((s) => s.openLaunchDialog);
  const install = useAppStore((s) => s.desktopHostInstall);
  const installDesktopHost = useAppStore((s) => s.installDesktopHost);
  const [copied, setCopied] = React.useState(false);
  const [vmHost, setVmHost] = React.useState<DesktopHostStatus | "error" | null>(null);

  React.useEffect(() => {
    if (!inVm || !api || api.desktopSocketUrl("/") === null) return;
    const controller = new AbortController();
    setVmHost(null);
    api.desktopHostStatus(controller.signal, projectPath).then(
      (status) => setVmHost(status),
      () => {
        if (!controller.signal.aborted) setVmHost("error");
      }
    );
    return () => controller.abort();
  }, [inVm, api, projectPath]);

  if (!api || api.desktopSocketUrl("/") === null) {
    return <DropdownEmpty>Desktops need a remote (HTTP) connection</DropdownEmpty>;
  }
  const vmNote = inVm ? vmDesktopNote(vmHost) : null;
  if (!inVm && !host?.available) {
    const hint = host?.installHint ?? null;
    return (
      <DropdownEmpty>
        <span className="block">Desktop — {host ? "missing host tools" : "not available on this daemon"}</span>
        {host?.canInstall || install.installing ? (
          <>
            <button
              type="button"
              disabled={install.installing}
              title={hint ?? undefined}
              onClick={(event) => {
                event.stopPropagation();
                void installDesktopHost();
              }}
              className="mt-1.5 flex items-center gap-1.5 rounded bg-neutral-800 px-2 py-1 text-xs not-italic text-neutral-200 transition-colors hover:bg-neutral-700 disabled:cursor-default disabled:opacity-70 coarse:py-2"
            >
              {install.installing ? <LoaderCircle size={12} className="animate-spin" /> : <Download size={12} />}
              {install.installing ? "Installing… this can take a few minutes" : "Install desktop tools"}
            </button>
            {install.error ? (
              <span className="mt-1 block whitespace-pre-wrap break-words text-[11px] not-italic text-danger-300">{install.error}</span>
            ) : null}
          </>
        ) : hint ? (
          <span className="mt-1 flex items-start gap-1 not-italic">
            <code className="min-w-0 flex-1 break-all rounded bg-neutral-950 px-1 py-0.5 font-mono text-[11px] text-neutral-400">
              {hint}
            </code>
            <button
              type="button"
              aria-label="Copy install command"
              title={copied ? "Copied" : "Copy install command"}
              onClick={(event) => {
                event.stopPropagation();
                void copyText(hint).then(() => setCopied(true));
              }}
              className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-neutral-500 hover:bg-neutral-800 hover:text-neutral-200 coarse:h-9 coarse:w-9"
            >
              <Copy size={11} />
            </button>
          </span>
        ) : null}
      </DropdownEmpty>
    );
  }
  const running = desktops
    .filter((d) => d.projectPath === projectPath && d.status === "running")
    .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt));
  return (
    <>
      <DropdownItem
        icon={<Monitor size={14} />}
        onClick={() => openLaunchDialog({ projectPath, targetDesktopId: null })}
      >
        {inVm ? "New desktop in the VM…" : "New desktop…"}
      </DropdownItem>
      {vmNote ? <DropdownEmpty>{vmNote}</DropdownEmpty> : null}
      {running.map((desktop) => (
        <DropdownItem
          key={desktop.id}
          icon={<Plus size={12} />}
          className="pl-4 text-[13px]"
          title={`Open app in desktop “${desktop.title || "Desktop"}”`}
          onClick={() => openLaunchDialog({ projectPath, targetDesktopId: desktop.id })}
        >
          Open app in {desktop.title || "Desktop"}
        </DropdownItem>
      ))}
    </>
  );
};

/**
 * The whiteboard entries (the Excalidraw plugin, while it is on): a new
 * whiteboard, and each `.excalidraw` file in `<project>/whiteboards/`, read
 * when the menu opens. Other `.excalidraw` files open from the file browser.
 */
const WhiteboardEntries: React.FC<{ projectPath: string }> = ({ projectPath }) => {
  const api = useAppStore((s) => s.api);
  const createWhiteboard = useAppStore((s) => s.createWhiteboard);
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  const [files, setFiles] = React.useState<FsEntry[]>([]);

  React.useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    api
      .listFiles(whiteboardsDirOf(projectPath), controller.signal)
      .then((listing) =>
        setFiles(
          listing.entries
            .filter((entry) => entry.kind === "file" && isWhiteboardFile(entry.name))
            .sort((a, b) => a.name.localeCompare(b.name))
        )
      )
      // No whiteboards folder yet is the common case: nothing to list.
      .catch(() => undefined);
    return () => controller.abort();
  }, [api, projectPath]);

  return (
    <>
      <DropdownItem icon={<PenTool size={14} />} onClick={() => void createWhiteboard()}>
        New whiteboard
      </DropdownItem>
      {files.map((file) => (
        <DropdownItem key={file.path} icon={<PenTool size={14} />} onClick={() => openWhiteboard(file.path)}>
          {whiteboardTitle(file.path)}
        </DropdownItem>
      ))}
    </>
  );
};

/**
 * The "+" new-tab button. In a project it lists detected shells and INSTALLED
 * agents (manage installs in Settings → Agents / Harnesses) plus built-in tools
 * and to-do lists; in a workspace context it offers only to-do lists. Choosing
 * an entry opens a tab in the current context.
 */
export const NewTabMenu: React.FC = () => {
  const openTab = useAppStore((s) => s.openTab);
  const openFileBrowser = useAppStore((s) => s.openFileBrowser);
  const openGit = useAppStore((s) => s.openGit);
  const openBrowser = useAppStore((s) => s.openBrowser);
  const loadDesktopHost = useAppStore((s) => s.loadDesktopHost);
  const api = useAppStore((s) => s.api);
  const ctx = useCurrentContext();
  const todos = useAppStore((s) => s.todos);
  const createTodo = useAppStore((s) => s.createTodo);
  const openTodo = useAppStore((s) => s.openTodo);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));
  const registry = useRegistry();
  // boxes: a box project offers agent chats and plain shells of the box's OS (spec §8.8);
  // desktops in a Linux VM run inside it, and are not offered in macOS / Windows VMs.
  const boxView = useProjectBox(
    ctx?.kind === "project" ? ctx.project.path : null,
    ctx?.kind === "project" ? ctx.project.box : undefined
  );
  const boxGates = newTabMenuGates(boxView?.info);

  const shells = boxShellChoices(
    registry.shells.filter((s) => s.enabled),
    boxView?.info.kind ?? null
  );
  // Only installed agents an adapter can actually drive: agent tabs are chat
  // only now (§1), so a catalog row with no `chat` block (the detect-only
  // `deepseek`) has no launch path left and must not be offered one (§5.3).
  const agents = registry.agents.filter((a) =>
    a.enabled && canOpenChat(a.id) && !(boxView?.info && a.chat?.adapter === "antigravity")
  );
  // Browser tabs need BOTH chromium detected on the host AND a transport that can
  // stream frames. The desktop unix socket has no browserChannel, so a browser
  // record would open a dead blank tab — gate the entry on the channel too.
  const browserHasChannel = !!api?.browserChannel();
  // Only Chromium-family entries count: firefox/system-browser can be enabled
  // on a host the daemon's puppeteer-core resolver would still 409 on.
  const browserHostReady = registry.browsers.some((b) => b.enabled && CHROMIUM_FAMILY_IDS.has(b.id));
  // boxes: a Linux box project's Chromium runs in its VM, so it needs none on the host.
  const browserEntry = browserMenuEntry({ hasChannel: browserHasChannel, hostChromium: browserHostReady, boxKind: boxView?.info.kind ?? null });

  const trigger = (
    // Opening the menu refreshes the desktop prerequisites: an install done
    // since connect shows up without a reconnect.
    <IconButton label="New tab" className="app-no-drag shrink-0 coarse:h-10 coarse:w-10" onClick={() => void loadDesktopHost()}>
      <Plus size={16} />
    </IconButton>
  );

  if (ctx?.kind === "workspace") {
    const workspaceTodos = todos.filter((t) => t.scope === "workspace" && t.refKey === ctx.key);
    return (
      <AdaptiveMenu title="New tab" trigger={trigger} width="w-60">
        <DropdownLabel>To-do lists</DropdownLabel>
        <DropdownItem icon={<ListTodo size={14} />} onClick={() => void createTodo("workspace", ctx.key)}>
          New to-do list
        </DropdownItem>
        {workspaceTodos.map((rec) => (
          <DropdownItem key={rec.id} icon={<ListTodo size={14} />} onClick={() => openTodo(rec)}>
            {rec.name}
          </DropdownItem>
        ))}
      </AdaptiveMenu>
    );
  }

  const projectTodos = ctx ? todos.filter((t) => t.scope === "project" && t.refKey === ctx.key) : [];

  return (
    <AdaptiveMenu title="New tab" trigger={trigger} width="w-60">
      <DropdownLabel>Shells</DropdownLabel>
      {shells.length === 0 && <DropdownEmpty>No shells detected</DropdownEmpty>}
      {shells.map((shell) => (
        <DropdownItem
          key={shell.id}
          icon={getRegistryIcon("shell", shell.id, 14)}
          onClick={() =>
            launchWithNotice(
              openTab({ kind: "shell", refId: shell.id, title: shell.name }),
              shell.name
            )
          }
        >
          {shell.name}
        </DropdownItem>
      ))}

      <DropdownSeparator />

      <DropdownLabel>Tools</DropdownLabel>
      <DropdownItem icon={<FolderTree size={14} />} onClick={() => openFileBrowser()}>
        File Browser
      </DropdownItem>
      <DropdownItem icon={<GitBranch size={14} />} onClick={() => openGit()}>
        Git
      </DropdownItem>
      {browserEntry.kind === "open" ? (
        <DropdownItem icon={<Globe size={14} />} onClick={() => void openBrowser()}>
          Browser
        </DropdownItem>
      ) : browserEntry.kind === "no-channel" ? (
        <DropdownEmpty>Browser — needs a remote (HTTP) connection</DropdownEmpty>
      ) : (
        <DropdownEmpty>Browser — install chromium on the host</DropdownEmpty>
      )}
      {ctx?.kind === "project" && boxGates.showDesktops ? (
        <DesktopEntries projectPath={ctx.project.path} inVm={boxGates.desktopsInVm} />
      ) : null}
      {ctx?.kind === "project" && !boxGates.showDesktops ? (
        <DropdownEmpty>{boxGates.desktopsUnavailable}</DropdownEmpty>
      ) : null}
      <DropdownItem
        icon={<ListTodo size={14} />}
        onClick={() => ctx && void createTodo("project", ctx.key, "to-dos")}
      >
        New to-do list
      </DropdownItem>
      {projectTodos.map((rec) => (
        <DropdownItem key={rec.id} icon={<ListTodo size={14} />} onClick={() => openTodo(rec)}>
          {rec.name}
        </DropdownItem>
      ))}
      {whiteboardsOn && ctx?.kind === "project" ? <WhiteboardEntries projectPath={ctx.project.path} /> : null}

      <DropdownSeparator />

      <DropdownLabel>Agents</DropdownLabel>
      {agents.length === 0 && <DropdownEmpty>No agents installed</DropdownEmpty>}
      {agents.map((agent) => (
        <AgentRow
          key={agent.id}
          agent={agent}
          projectPath={ctx?.kind === "project" ? ctx.project.path : undefined}
          inBox={boxView !== null}
        />
      ))}
    </AdaptiveMenu>
  );
};
