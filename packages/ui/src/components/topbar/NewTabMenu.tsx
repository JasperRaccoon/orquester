import React from "react";
import {
  Copy,
  Download,
  FolderTree,
  GitBranch,
  Globe,
  ListTodo,
  LoaderCircle,
  Monitor,
  MonitorUp,
  PenTool,
  Plus,
  Search
} from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID, type DesktopHostStatus, type FsEntry } from "@orquester/api";
import { CHROMIUM_FAMILY_IDS } from "@orquester/registry";
import { browserMenuEntry } from "../browser/browser-tab.logic";
import { AdaptiveMenu, Button, DropdownContext, DropdownItem, Glide, IconButton } from "../ui";
import { getRegistryIcon } from "../../icons";
import { useMediaQuery, useRegistry } from "../../hooks";
import { useAppStore, useCurrentContext, type TabContext } from "../../store/app";
import { cn } from "../../lib/cn";
import { launchWithNotice, noticeOnFailure } from "../../lib/launch-notice";
import { canOpenChat } from "../../lib/session-kind";
import { copyText } from "../../lib/clipboard";
import { isComposingKey } from "../../lib/ime";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { isWhiteboardFile, whiteboardTitle, whiteboardsDirOf } from "../../lib/whiteboard";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import { boxShellChoices, newTabMenuGates, vmDesktopNote } from "../boxes/surfaces/box-surfaces.logic";
import { AgentLaunchRow, type AgentFold } from "./AgentLaunchRow";
import { LaunchCursor, launchDomId, LaunchRow, Unavailable } from "./launch-parts";
import { bestEntry, filterEntries, type LaunchEntry } from "./new-tab.logic";

/** An entry of the launcher that is not an agent (those carry their own row). */
interface PlainEntry extends LaunchEntry {
  icon: React.ReactNode;
  run: () => void;
}

/**
 * The project's whiteboards — each `.excalidraw` file in `<project>/whiteboards/` —
 * read when the launcher opens. Other `.excalidraw` files open from the file browser.
 */
function useWhiteboardFiles(projectPath: string | null): FsEntry[] {
  const api = useAppStore((s) => s.api);
  const [files, setFiles] = React.useState<FsEntry[]>([]);
  React.useEffect(() => {
    if (!api || projectPath === null) return;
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
  return files;
}

/** boxes: what a desktop in the project's VM would lack, asked of the VM while the launcher is open. */
function useVmDesktopNote(projectPath: string, inVm: boolean): string | null {
  const api = useAppStore((s) => s.api);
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
  return inVm ? vmDesktopNote(vmHost) : null;
}

/**
 * Why the host cannot run desktops, with a button that installs its
 * missing packages when the daemon can run apt-get as root (else the command to copy).
 */
const DesktopHostGap: React.FC = () => {
  const host = useAppStore((s) => s.desktopHost);
  const install = useAppStore((s) => s.desktopHostInstall);
  const installDesktopHost = useAppStore((s) => s.installDesktopHost);
  const [copied, setCopied] = React.useState(false);
  const hint = host?.installHint ?? null;
  return (
    <Unavailable label="Desktop" reason={host ? "Missing host tools" : "Not available on this daemon"}>
      {host?.canInstall || install.installing ? (
        <>
          <Button
            size="sm"
            variant="secondary"
            disabled={install.installing}
            title={hint ?? undefined}
            onClick={() => void installDesktopHost()}
            className="mt-1.5"
          >
            {install.installing ? <LoaderCircle size={12} className="animate-spin" /> : <Download size={12} />}
            {install.installing ? "Installing…" : "Install desktop tools"}
          </Button>
          {install.installing ? <p className="mt-1 text-xs text-neutral-500">This can take a few minutes.</p> : null}
          {install.error ? (
            <p className="mt-1 whitespace-pre-wrap text-xs text-danger-300 [overflow-wrap:anywhere]">{install.error}</p>
          ) : null}
        </>
      ) : hint ? (
        <span className="mt-1 flex items-start gap-1">
          <code className="min-w-0 flex-1 break-all rounded bg-neutral-950 px-1.5 py-1 font-mono text-micro text-neutral-300">{hint}</code>
          <IconButton
            label={copied ? "Copied" : "Copy install command"}
            onClick={() => void copyText(hint).then(setCopied)}
          >
            <Copy size={13} />
          </IconButton>
        </span>
      ) : null}
    </Unavailable>
  );
};

const Group: React.FC<{ label: string; className?: string; children: React.ReactNode }> = ({ label, className, children }) => (
  <div role="group" aria-label={label} className={cn("min-w-0", className)}>
    <p className="px-2 pb-1 text-xs font-medium text-neutral-400 max-md:text-ui">{label}</p>
    {children}
  </div>
);

/**
 * What a project can open, as a launcher: installed agents first, each a row
 * that starts it and unfolds its options and past conversations; then the
 * built-in tools, terminals, and what the project already holds (to-do lists,
 * whiteboards, running desktops). The filter keeps the keyboard: arrows move
 * the cursor through what is shown, Enter starts it.
 */
const ProjectLauncher: React.FC<{ ctx: Extract<TabContext, { kind: "project" }> }> = ({ ctx }) => {
  const projectPath = ctx.project.path;
  const { close } = React.useContext(DropdownContext);
  const openTab = useAppStore((s) => s.openTab);
  const openFileBrowser = useAppStore((s) => s.openFileBrowser);
  const openGit = useAppStore((s) => s.openGit);
  const openBrowser = useAppStore((s) => s.openBrowser);
  const openLaunchDialog = useAppStore((s) => s.openLaunchDialog);
  const openSettings = useAppStore((s) => s.openSettings);
  const api = useAppStore((s) => s.api);
  const todos = useAppStore((s) => s.todos);
  const createTodo = useAppStore((s) => s.createTodo);
  const openTodo = useAppStore((s) => s.openTodo);
  const desktops = useAppStore((s) => s.desktops);
  const desktopHost = useAppStore((s) => s.desktopHost);
  const createWhiteboard = useAppStore((s) => s.createWhiteboard);
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));
  const registry = useRegistry();
  // boxes: a box project offers agent chats and plain shells of the box's OS;
  // desktops in a Linux VM run inside it, and are not offered in macOS / Windows VMs.
  const boxView = useProjectBox(projectPath, ctx.project.box);
  const boxGates = newTabMenuGates(boxView?.info);
  const whiteboards = useWhiteboardFiles(whiteboardsOn ? projectPath : null);

  const shells = boxShellChoices(registry.shells.filter((s) => s.enabled), boxView?.info.kind ?? null);
  // Only installed agents an adapter can actually drive: agent tabs are chat
  // only now, so a catalog row with no `chat` block (the detect-only
  // `deepseek`) has no launch path left and must not be offered one.
  const agents = registry.agents.filter((a) =>
    a.enabled && canOpenChat(a.id) && !(boxView?.info && a.chat?.adapter === "antigravity")
  );
  // Browser tabs need BOTH chromium detected on the host AND a transport that can
  // stream frames. The desktop unix socket has no browserChannel, so a browser
  // record would open a dead blank tab — gate the entry on the channel too.
  const browserEntry = browserMenuEntry({
    hasChannel: !!api?.browserChannel(),
    // Only Chromium-family entries count: firefox/system-browser can be enabled
    // on a host the daemon's puppeteer-core resolver would still 409 on.
    hostChromium: registry.browsers.some((b) => b.enabled && CHROMIUM_FAMILY_IDS.has(b.id)),
    // boxes: a Linux box project's Chromium runs in its VM, so it needs none on the host.
    boxKind: boxView?.info.kind ?? null
  });
  // Desktops stream over WebSockets, and need the host's packages — or, in a
  // Linux VM, none: what is missing there is installed when a desktop opens.
  const desktopsStream = !!api && api.desktopSocketUrl("/") !== null;
  const inVm = boxGates.desktopsInVm;
  const desktopReady = boxGates.showDesktops && desktopsStream && (inVm || !!desktopHost?.available);
  const vmNote = useVmDesktopNote(projectPath, boxGates.showDesktops && inVm);

  const agentEntries = agents.map((agent) => ({ id: `agent-${agent.id}`, label: agent.name, keywords: `agent ${agent.id}`, agent }));
  const tools: PlainEntry[] = [
    { id: "files", label: "File Browser", icon: <FolderTree size={15} />, run: openFileBrowser },
    { id: "git", label: "Git", keywords: "changes history branches", icon: <GitBranch size={15} />, run: openGit },
    ...(browserEntry.kind === "open"
      ? [{ id: "browser", label: "Browser", keywords: "web chromium", icon: <Globe size={15} />, run: () => void openBrowser() }]
      : []),
    ...(desktopReady
      ? [
          {
            id: "desktop",
            label: inVm ? "New desktop in the VM…" : "New desktop…",
            keywords: "app window",
            icon: <Monitor size={15} />,
            run: () => openLaunchDialog({ projectPath, targetDesktopId: null })
          }
        ]
      : []),
    { id: "todo", label: "New to-do list", keywords: "tasks", icon: <ListTodo size={15} />, run: () => void noticeOnFailure(createTodo("project", ctx.key, "to-dos"), "Could not create the to-do list") },
    ...(whiteboardsOn
      ? [{ id: "whiteboard", label: "New whiteboard", keywords: "excalidraw drawing", icon: <PenTool size={15} />, run: () => void createWhiteboard() }]
      : [])
  ];
  const terminals: PlainEntry[] = shells.map((shell) => ({
    id: `shell-${shell.id}`,
    label: shell.name,
    keywords: "terminal shell",
    icon: getRegistryIcon("shell", shell.id, 15),
    run: () => launchWithNotice(openTab({ kind: "shell", refId: shell.id, title: shell.name }), shell.name)
  }));
  const existing: PlainEntry[] = [
    ...(desktopReady
      ? desktops
          .filter((d) => d.projectPath === projectPath && d.status === "running")
          .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt))
          .map((desktop) => ({
            id: `desktop-${desktop.id}`,
            label: `Open app in ${desktop.title || "Desktop"}`,
            icon: <MonitorUp size={15} />,
            run: () => openLaunchDialog({ projectPath, targetDesktopId: desktop.id })
          }))
      : []),
    ...todos
      .filter((t) => t.scope === "project" && t.refKey === ctx.key)
      .map((rec) => ({ id: `todo-${rec.id}`, label: rec.name, keywords: "to-do list", icon: <ListTodo size={15} />, run: () => openTodo(rec) })),
    ...whiteboards.map((file) => ({
      id: `whiteboard-${file.path}`,
      label: whiteboardTitle(file.path),
      keywords: "whiteboard",
      icon: <PenTool size={15} />,
      run: () => openWhiteboard(file.path)
    }))
  ];

  const [query, setQuery] = React.useState("");
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [fold, setFold] = React.useState<{ agent: string; fold: AgentFold } | null>(null);
  const inputRef = React.useRef<HTMLInputElement>(null);
  // A finger has no cursor: a lit row there would read as chosen, until keys are used.
  const canHover = useMediaQuery("(hover: hover)");
  // With a mouse the menu opens in the filter; on a touch screen that would raise the keyboard over the list.
  const typesAtOnce = useMediaQuery("(pointer: fine)");
  const [keyed, setKeyed] = React.useState(false);
  const showsCursor = canHover || keyed;

  const filtering = query.trim() !== "";
  const shownAgents = filterEntries(agentEntries, query);
  const groups = [
    { label: "Tools", entries: filterEntries(tools, query) },
    { label: "Terminals", entries: filterEntries(terminals, query) },
    { label: "In this project", entries: filterEntries(existing, query) }
  ];
  const side: LaunchEntry[] = groups.flatMap((group) => group.entries);
  const shown: LaunchEntry[] = [...shownAgents, ...side];
  const at = shown.find((entry) => entry.id === cursor)?.id ?? bestEntry(shown, query)?.id ?? null;

  const move = (to: LaunchEntry | undefined) => {
    if (!to) return;
    setKeyed(true);
    setCursor(to.id);
    document.getElementById(launchDomId(to.id))?.scrollIntoView({ block: "nearest" });
    inputRef.current?.focus({ preventScroll: true });
  };
  const onKeyDown = (event: React.KeyboardEvent) => {
    // An input method's own keys (picking a candidate) are not the menu's.
    if (isComposingKey(event)) return;
    const typing = event.target instanceof HTMLInputElement;
    // The search field of an agent's models keeps its own keys.
    if (typing && event.target !== inputRef.current) return;
    const index = shown.findIndex((entry) => entry.id === at);
    if (event.key === "ArrowDown") {
      event.preventDefault();
      move(shown[(index + 1) % shown.length]);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      move(shown[(index <= 0 ? shown.length : index) - 1]);
    } else if (!filtering && (event.key === "ArrowRight" || event.key === "ArrowLeft") && shownAgents.length > 0) {
      // Between the two columns, while there is no text to move the caret in.
      const inAgents = index < shownAgents.length;
      if (inAgents !== (event.key === "ArrowRight")) return;
      event.preventDefault();
      move(inAgents ? side[0] : shownAgents[0]);
    } else if (event.key === "Enter" && (typing || event.target === event.currentTarget) && at !== null) {
      event.preventDefault();
      // Still held from opening the menu on "+": that press launches nothing.
      if (!event.repeat) document.getElementById(launchDomId(at))?.click();
    } else if (!typing && event.key.length === 1 && event.key !== " " && !event.ctrlKey && !event.metaKey && !event.altKey) {
      // Typing anywhere in the menu filters it: the key lands in the field it moves to.
      inputRef.current?.focus({ preventScroll: true });
    }
  };
  const plain = (entry: PlainEntry) => (
    <LaunchRow key={entry.id} id={entry.id} icon={entry.icon} label={entry.label} title={entry.label} onLaunch={entry.run} />
  );
  const twoColumns = (shownAgents.length > 0 || !filtering) && (side.length > 0 || !filtering);

  return (
    <LaunchCursor.Provider value={React.useMemo(() => ({ id: showsCursor ? at : null, point: setCursor }), [at, showsCursor])}>
      <div onKeyDown={onKeyDown} tabIndex={typesAtOnce ? undefined : 0} className="focus:outline-none">
        <label className="-mx-1 -mt-1 flex h-11 items-center gap-2.5 border-b border-neutral-800 px-3.5 md:sticky md:-top-1 md:z-10 md:bg-neutral-900 max-md:mx-0 max-md:mb-2 max-md:mt-0 max-md:rounded-lg max-md:border-0 max-md:bg-neutral-800/60">
          <Search size={15} aria-hidden className="shrink-0 text-neutral-500" />
          <input
            ref={inputRef}
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setCursor(null);
            }}
            placeholder="Start an agent or open a tool…"
            aria-label="Filter what to open"
            autoComplete="off"
            autoCorrect="off"
            autoCapitalize="off"
            spellCheck={false}
            enterKeyHint="go"
            // 16px on a phone: iOS zooms the page into any smaller field.
            className="h-full min-w-0 flex-1 bg-transparent text-ui text-neutral-100 placeholder:text-neutral-500 focus:outline-none max-md:text-base"
          />
        </label>
        <div
          role="menu"
          aria-label="New tab"
          className={cn("relative grid grid-cols-1 gap-x-2 gap-y-4 pb-1 pt-2.5", twoColumns && "md:grid-cols-[minmax(0,1fr)_13rem]")}
        >
          <Glide active={showsCursor && at !== null ? `${at} ${fold?.agent ?? ""}${fold?.fold ?? ""} ${shown.map((e) => e.id).join(" ")}` : null} />
          {(shownAgents.length > 0 || !filtering) && (
            <Group label="Agents">
              {agents.length === 0 && (
                <div className="flex flex-col items-start gap-2 px-2 py-1.5">
                  <p className="text-ui text-neutral-500">No agent is installed on this server yet.</p>
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => {
                      close();
                      openSettings("agents");
                    }}
                  >
                    Install an agent
                  </Button>
                </div>
              )}
              {shownAgents.map(({ id, agent }) => (
                <AgentLaunchRow
                  key={id}
                  id={id}
                  agent={agent}
                  projectPath={projectPath}
                  inBox={boxView !== null}
                  fold={fold?.agent === agent.id ? fold.fold : null}
                  onFold={(next) => setFold(next && { agent: agent.id, fold: next })}
                />
              ))}
            </Group>
          )}
          {(side.length > 0 || !filtering) && (
            <div className="flex min-w-0 flex-col gap-4">
              {groups.map(({ label, entries }) => {
                if (entries.length === 0 && (filtering || label === "In this project")) return null;
                return (
                  <Group key={label} label={label}>
                    {entries.map(plain)}
                    {label === "Terminals" && entries.length === 0 && (
                      <p className="px-2 py-1.5 text-ui text-neutral-500">No shells detected</p>
                    )}
                    {label === "Tools" && !filtering && (
                      <>
                        {vmNote && desktopReady ? <p className="px-2 pb-1 text-pretty text-xs text-neutral-500">{vmNote}</p> : null}
                        {browserEntry.kind === "no-channel" ? (
                          <Unavailable label="Browser" reason="Needs a remote (HTTP) connection" />
                        ) : browserEntry.kind === "no-chromium" ? (
                          <Unavailable label="Browser" reason="Install Chromium on the host" />
                        ) : null}
                        {!boxGates.showDesktops && boxGates.desktopsUnavailable ? (
                          <Unavailable label="Desktops" reason={boxGates.desktopsUnavailable.replace(/^Desktops — n/, "N")} />
                        ) : !desktopsStream ? (
                          <Unavailable label="Desktops" reason="Need a remote (HTTP) connection" />
                        ) : !desktopReady ? (
                          <DesktopHostGap />
                        ) : null}
                      </>
                    )}
                  </Group>
                );
              })}
            </div>
          )}
          {shown.length === 0 && filtering && (
            <p className="px-2 pb-4 pt-2 text-center text-ui text-neutral-400 [overflow-wrap:anywhere]">Nothing here is called “{query.trim()}”.</p>
          )}
        </div>
      </div>
    </LaunchCursor.Provider>
  );
};

/** A workspace has no project to run things in: only its to-do lists open there. */
const WorkspaceMenu: React.FC<{ contextKey: string }> = ({ contextKey }) => {
  const todos = useAppStore((s) => s.todos);
  const createTodo = useAppStore((s) => s.createTodo);
  const openTodo = useAppStore((s) => s.openTodo);
  return (
    <>
      <DropdownItem icon={<Plus size={14} />} onClick={() => void noticeOnFailure(createTodo("workspace", contextKey), "Could not create the to-do list")}>
        New to-do list
      </DropdownItem>
      {todos
        .filter((t) => t.scope === "workspace" && t.refKey === contextKey)
        .map((rec) => (
          <DropdownItem key={rec.id} icon={<ListTodo size={14} />} title={rec.name} onClick={() => openTodo(rec)}>
            {rec.name}
          </DropdownItem>
        ))}
    </>
  );
};

/**
 * The "+" new-tab button and its menu. In a project it is the launcher:
 * INSTALLED agents (manage installs in Settings → Agents / Harnesses), built-in
 * tools, detected shells, to-do lists and whiteboards; in a workspace context
 * it offers only to-do lists. Choosing an entry opens a tab in the current context.
 */
export const NewTabMenu: React.FC = () => {
  const loadDesktopHost = useAppStore((s) => s.loadDesktopHost);
  const ctx = useCurrentContext();

  const trigger = (
    // Opening the menu refreshes the desktop prerequisites: an install done
    // since connect shows up without a reconnect.
    <IconButton label="New tab" className="app-no-drag shrink-0" onClick={() => void loadDesktopHost()}>
      <Plus size={16} />
    </IconButton>
  );
  if (ctx?.kind !== "project") {
    return (
      <AdaptiveMenu title="New tab" trigger={trigger} width="w-60">
        {ctx && <WorkspaceMenu contextKey={ctx.key} />}
      </AdaptiveMenu>
    );
  }
  return (
    <AdaptiveMenu title="New tab" ariaLabel="New tab" role="dialog" focusOnOpen trigger={trigger} width="w-[35rem]">
      <ProjectLauncher ctx={ctx} />
    </AdaptiveMenu>
  );
};
