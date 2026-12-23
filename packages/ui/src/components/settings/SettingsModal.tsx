import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  Boxes,
  ChevronLeft,
  ChevronRight,
  FileCog,
  Gauge,
  Github,
  MessageSquare,
  Network,
  Palette,
  Puzzle,
  Search,
  Server,
  SlidersHorizontal,
  Smartphone,
  Users,
  Wrench,
  X
} from "lucide-react";
import { cn } from "../../lib/cn";
import { Modal, ModalCloseButton } from "../ui";
import { useIsDesktop } from "../../hooks";
import { useAppStore } from "../../store/app";
import { AgentAccountsSettings } from "./AgentAccountsSettings";
import { AgentConfigSettings } from "./AgentConfigSettings";
import { AgentsSettings } from "./AgentsSettings";
import { AgentToolsSettings } from "./AgentToolsSettings";
import { AppearanceSettings } from "./AppearanceSettings";
import { ChatSettings } from "./ChatSettings";
import { DevicesSettings } from "./DevicesSettings";
import { GeneralSettings } from "./GeneralSettings";
import { GitHostingSettings } from "./GitHostingSettings";
import { HostStatusSettings } from "./HostStatusSettings";
import { MachinesSettings } from "./MachinesSettings";
import { PluginsSettings } from "./PluginsSettings";
import { ServerSettings } from "./ServerSettings";
import { SettingsPageTitleContext } from "./primitives";
import { UsageSettings } from "./UsageSettings";

type SectionId =
  | "general"
  | "appearance"
  | "chat"
  | "agent-tools"
  | "agents"
  | "agent-config"
  | "accounts"
  | "usage"
  | "git-hosting"
  | "plugins"
  | "server"
  | "system"
  | "machines"
  | "devices";

type GroupId = "personal" | "agents" | "integrations" | "server";

interface SectionDef {
  id: SectionId;
  group: GroupId;
  label: string;
  icon: React.ReactNode;
  desc: string;
  /** Extra search terms: the settings a page holds, so search finds them. */
  keywords: string[];
  /**
   * The page fills the content area and scrolls inside itself (its
   * `SettingsPage` is `fill`), rather than scrolling with the content area.
   */
  fill?: boolean;
  render: () => React.ReactNode;
}

const GROUPS: { id: GroupId; label: string }[] = [
  { id: "personal", label: "Personal" },
  { id: "agents", label: "Agents" },
  { id: "integrations", label: "Integrations" },
  { id: "server", label: "Server" }
];

const SECTIONS: SectionDef[] = [
  {
    id: "general",
    group: "personal",
    label: "General",
    icon: <SlidersHorizontal size={15} />,
    desc: "Window, tabs, notifications and app version",
    keywords: ["app", "titlebar", "confirm", "close", "background", "tray", "push", "notifications", "reload", "runtime", "version", "about"],
    render: () => <GeneralSettings />
  },
  {
    id: "appearance",
    group: "personal",
    label: "Appearance",
    icon: <Palette size={15} />,
    desc: "Colour scheme, light/dark mode and terminal font",
    keywords: ["theme", "color", "colour", "dark", "light", "mode", "scheme", "font", "terminal", "size"],
    render: () => <AppearanceSettings />
  },
  {
    id: "chat",
    group: "personal",
    label: "Agent chat",
    icon: <MessageSquare size={15} />,
    desc: "Composer, voice dictation, resuming interrupted turns, usage limits, SSH aliases",
    keywords: ["composer", "voice", "dictation", "speech", "microphone", "language", "whisper", "steer", "queue", "enter", "skills", "slash", "continue", "restart", "resume", "interrupted", "usage", "limit", "failover", "account", "ssh", "include", "alias"],
    render: () => <ChatSettings />
  },
  {
    // Unified MCP §7.6: between Agent chat and the agent CLIs.
    id: "agent-tools",
    group: "agents",
    label: "Agent tools",
    icon: <Wrench size={15} />,
    desc: "Approval grants for Orquester tools in agent chats",
    keywords: ["mcp", "orquester", "tools", "grants", "revoke", "approval", "workflow", "desktops", "admin", "permissions"],
    render: () => <AgentToolsSettings />
  },
  {
    id: "agents",
    group: "agents",
    label: "Harnesses",
    icon: <Boxes size={15} />,
    desc: "Install and update agent CLIs, harness options",
    keywords: ["agents", "install", "update", "version", "claude", "codex", "grok", "antigravity", "agy", "timeout", "stream", "cli"],
    render: () => <AgentsSettings />
  },
  {
    // Agent profiles spec §5.4: the per-agent global config editor, moved here from the rail.
    id: "agent-config",
    group: "agents",
    label: "Agent config",
    icon: <FileCog size={15} />,
    desc: "Each agent's own global setup, used by Global chats",
    keywords: [
      "profile", "global", "mcp", "servers", "skills", "plugins", "marketplaces", "hooks", "commands",
      "instructions", "claude.md", "agents.md", "claude", "codex", "grok", "opencode", "import", "copy"
    ],
    fill: true,
    render: () => <AgentConfigSettings />
  },
  {
    id: "accounts",
    group: "agents",
    label: "Accounts",
    icon: <Users size={15} />,
    desc: "Managed Claude, Codex & Grok logins",
    keywords: ["login", "credentials", "auth", "import", "default", "device", "claude", "codex", "grok", "reauth"],
    render: () => <AgentAccountsSettings />
  },
  {
    id: "usage",
    group: "agents",
    label: "Usage",
    icon: <Gauge size={15} />,
    desc: "Quota overview and the top-bar usage chip",
    keywords: ["quota", "limits", "rate", "chip", "top bar", "reset", "plan"],
    render: () => <UsageSettings />
  },
  {
    id: "git-hosting",
    group: "integrations",
    label: "Git hosting",
    icon: <Github size={15} />,
    desc: "GitHub & Bitbucket accounts, SSH keys and repo access",
    keywords: ["github", "bitbucket", "data center", "token", "pat", "ssh", "key", "repo", "identity", "git"],
    render: () => <GitHostingSettings />
  },
  {
    id: "plugins",
    group: "integrations",
    label: "Plugins",
    icon: <Puzzle size={15} />,
    desc: "Optional built-in features",
    keywords: [
      "plugin",
      "plugins",
      "typescript",
      "tsc",
      "ts-rust",
      "tsc-rs",
      "tsrs",
      "typecheck",
      "knowledge",
      "graph",
      "mykg",
      "notes",
      "collections",
      "image",
      "gpt image",
      "generate image",
      "picture"
    ],
    render: () => <PluginsSettings />
  },
  {
    id: "server",
    group: "server",
    label: "Server",
    icon: <Server size={15} />,
    desc: "Workspaces directory, remote access and archived data",
    keywords: ["daemon", "workspaces", "directory", "http", "host", "port", "password", "remote", "archived", "protect"],
    render: () => <ServerSettings />
  },
  {
    id: "system",
    group: "server",
    label: "Host status",
    icon: <Activity size={15} />,
    desc: "CPU, memory, disk, processes and listening ports",
    keywords: ["system", "cpu", "memory", "ram", "disk", "processes", "ports", "kill", "resources"],
    render: () => <HostStatusSettings />
  },
  {
    // Tailnet machines (spec 2026-11-22 §4.1, §6): a core section — discovery needs no plugin.
    id: "machines",
    group: "server",
    label: "Machines",
    icon: <Network size={15} />,
    desc: "Your tailnet and paired machines, and what agents may do on each",
    keywords: ["machine", "machines", "tailnet", "tailscale", "pair", "ssh", "wake", "hidden", "visibility", "byo", "own machine"],
    render: () => <MachinesSettings />
  },
  {
    // Device simulators plugin (devices spec §10.5).
    id: "devices",
    group: "server",
    label: "Devices",
    icon: <Smartphone size={15} />,
    desc: "iOS simulators and Android emulators for chats",
    keywords: ["device", "devices", "simulator", "emulator", "ios", "iphone", "ipad", "android", "pixel", "mac", "kvm", "avd"],
    render: () => <DevicesSettings />
  }
];

/**
 * Old section ids other code (or an older bookmark of the store) may still ask
 * for, mapped onto their new home. The agent profile (the per-agent global
 * config editor) was a rail panel before it became Agent config.
 */
const SECTION_ALIASES: Record<string, SectionId> = {
  app: "general",
  daemon: "server",
  profile: "agent-config",
  "agent-profile": "agent-config"
};

const findSection = (id: string | null | undefined): SectionDef | undefined => {
  if (!id) return undefined;
  const resolved = SECTION_ALIASES[id] ?? id;
  return SECTIONS.find((s) => s.id === resolved);
};

const matches = (section: SectionDef, query: string) => {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return [section.label, section.desc, ...section.keywords].some((t) => t.toLowerCase().includes(q));
};

/** Nav entries grouped under their headers, filtered by the search box. */
const useGroupedSections = (query: string) =>
  useMemo(
    () =>
      GROUPS.map((g) => ({
        ...g,
        sections: SECTIONS.filter((s) => s.group === g.id && matches(s, query))
      })).filter((g) => g.sections.length > 0),
    [query]
  );

const SearchBox: React.FC<{
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  inputRef?: React.Ref<HTMLInputElement>;
}> = ({ value, onChange, onSubmit, inputRef }) => (
  <div className="relative">
    <Search size={13} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
    <input
      ref={inputRef}
      type="search"
      aria-label="Search settings"
      placeholder="Search settings"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === "Enter") onSubmit();
        // Clear first; a second Escape falls through to the modal and closes it.
        if (e.key === "Escape" && value) {
          e.stopPropagation();
          e.nativeEvent.stopImmediatePropagation();
          onChange("");
        }
      }}
      className={cn(
        // 16px text on touch so iOS does not zoom the page in on focus.
        "h-8 w-full rounded-md border border-neutral-800 bg-neutral-900 pl-8 pr-8 text-sm text-neutral-100 coarse:h-10 coarse:text-base coarse:placeholder:text-sm",
        "placeholder:text-neutral-500 focus:border-neutral-600 focus:outline-none",
        "focus-visible:ring-1 focus-visible:ring-neutral-600 transition-colors",
        "[&::-webkit-search-cancel-button]:hidden"
      )}
    />
    {value && (
      <button
        type="button"
        aria-label="Clear search"
        onClick={() => onChange("")}
        className={cn(
          "absolute right-1 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded text-neutral-500",
          "hover:bg-neutral-800 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
          "coarse:h-8 coarse:w-8"
        )}
      >
        <X size={12} />
      </button>
    )}
  </div>
);

export const SettingsModal: React.FC = () => {
  const open = useAppStore((s) => s.settingsOpen);
  const setOpen = useAppStore((s) => s.setSettingsOpen);
  const loadAgentAccounts = useAppStore((s) => s.loadAgentAccounts);
  const isDesktop = useIsDesktop();
  const requestedSection = useAppStore((s) => s.settingsSection);
  const [section, setSection] = useState<SectionId | null>(null);
  const [query, setQuery] = useState("");
  const searchRef = useRef<HTMLInputElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const grouped = useGroupedSections(query);

  // Mobile resets to the category list each time it closes; the desktop keeps
  // the last page so reopening lands where the user left off. Managed accounts
  // are refreshed on open in case another client changed them.
  //
  // A caller may deep-link a section — the agent-auth toast opens Accounts
  // (§7.7) — so an opening modal honours the request. The name is validated
  // against the real list: it arrives as a plain string so the store stays
  // free of this module's union.
  useEffect(() => {
    if (!open) {
      setQuery("");
      if (!isDesktop) setSection(null);
      return;
    }
    void loadAgentAccounts();
  }, [open, loadAgentAccounts, isDesktop]);

  // Taken once: a later request for the same section, after the user moved on
  // inside the open modal, must still change the page.
  useEffect(() => {
    if (!open || requestedSection === null) return;
    const requested = findSection(requestedSection);
    if (requested) setSection(requested.id);
    useAppStore.setState({ settingsSection: null });
  }, [open, requestedSection]);

  // A new page starts at its top, not wherever the previous one was scrolled.
  useEffect(() => {
    contentRef.current?.scrollTo({ top: 0 });
  }, [section]);

  const close = () => setOpen(false);
  const firstMatch = grouped[0]?.sections[0];

  // --- Desktop: grouped side nav + content ---
  if (isDesktop) {
    const current = findSection(section) ?? SECTIONS[0];
    return (
      <Modal
        open={open}
        onClose={close}
        ariaLabel="Settings"
        // A landscape phone is "desktop" wide but under 500px tall: the dialog takes all the height there is.
        // So does a laptop-height window (≤800px), with a tighter nav, so every section shows without scrolling.
        className="h-[88dvh] max-w-6xl [@media(max-height:800px)]:h-full"
      >
        <nav
          aria-label="Settings sections"
          className="flex w-52 shrink-0 flex-col border-r border-neutral-800 bg-neutral-950/40 lg:w-60"
        >
          <div className="space-y-3 p-3 pb-2 short:space-y-0 short:pt-2">
            <p className="px-1 text-sm font-semibold text-neutral-100 short:hidden">Settings</p>
            <SearchBox
              value={query}
              onChange={setQuery}
              onSubmit={() => firstMatch && setSection(firstMatch.id)}
              inputRef={searchRef}
            />
          </div>
          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-2 pb-3 pt-2 [@media(min-height:501px)_and_(max-height:800px)]:space-y-3 short:space-y-2">
            {grouped.length === 0 && <NoMatch query={query} />}
            {grouped.map((g) => (
              <div key={g.id} className="space-y-0.5">
                <p className="px-2 pb-1 text-[10px] font-medium uppercase tracking-wider text-neutral-500">
                  {g.label}
                </p>
                {g.sections.map((s) => {
                  const active = current.id === s.id;
                  return (
                    <button
                      key={s.id}
                      type="button"
                      aria-current={active ? "page" : undefined}
                      onClick={() => setSection(s.id)}
                      title={s.desc}
                      className={cn(
                        "flex w-full min-w-0 items-center gap-2.5 rounded-md px-2 py-1.5 text-left text-sm transition-colors duration-150 coarse:py-2.5 [@media(not_(pointer:coarse))_and_(max-height:800px)]:py-1",
                        "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500",
                        active
                          ? "bg-neutral-800 text-neutral-100"
                          : "text-neutral-400 hover:bg-neutral-800/50 hover:text-neutral-200 active:bg-neutral-800/70"
                      )}
                    >
                      <span className={cn("shrink-0", active ? "text-neutral-200" : "text-neutral-500")}>{s.icon}</span>
                      <span className="min-w-0 truncate">{s.label}</span>
                    </button>
                  );
                })}
              </div>
            ))}
          </div>
        </nav>
        <div className="relative flex min-w-0 flex-1 flex-col">
          {/* Backed, so a page scrolling under it doesn't show through the button. */}
          <div className="absolute right-3 top-3 z-10 rounded-md bg-neutral-900 short:right-2 short:top-2">
            <ModalCloseButton onClose={close} />
          </div>
          <div
            ref={contentRef}
            className={cn(
              "min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 pb-6 pt-6 lg:px-8 lg:pt-7 short:!px-4 short:!pb-4 short:!pt-4",
              TOUCH_FIELDS,
              current.fill && "flex flex-col"
            )}
          >
            <PageEnter key={current.id} fill={current.fill}>
              {current.render()}
            </PageEnter>
          </div>
        </div>
      </Modal>
    );
  }

  // --- Mobile: category list → page with a back button ---
  const currentMobile = findSection(section);
  return (
    <Modal
      open={open}
      // Back (and Escape) inside a page returns to the list, like the header's
      // back arrow; from the list it closes. A backdrop tap always closes.
      onClose={currentMobile ? () => setSection(null) : close}
      onBackdropClick={close}
      ariaLabel="Settings"
      // All the height the backdrop leaves (it keeps clear of the notch and the home indicator).
      className="h-full"
    >
      <div className="flex w-full min-w-0 flex-col">
        <div className="flex h-12 shrink-0 items-center gap-1 border-b border-neutral-800 px-2 coarse:h-14 coarse:px-3">
          {currentMobile ? (
            <button
              type="button"
              aria-label="Back"
              onClick={() => setSection(null)}
              className={cn(HEADER_BUTTON, "text-neutral-300")}
            >
              <ChevronLeft size={18} />
            </button>
          ) : (
            <span className="w-2 shrink-0" />
          )}
          <h2 className="min-w-0 flex-1 truncate text-sm font-medium text-neutral-100">
            {currentMobile ? currentMobile.label : "Settings"}
          </h2>
          <ModalCloseButton onClose={close} />
        </div>

        <div ref={contentRef} className={cn("min-h-0 flex-1 overflow-y-auto overscroll-contain", TOUCH_FIELDS)}>
          {currentMobile ? (
            <PageEnter
              key={currentMobile.id}
              fill={currentMobile.fill}
              className={cn("p-4 max-[359px]:px-3", currentMobile.fill && "h-full")}
            >
              <SettingsPageTitleContext.Provider value={false}>{currentMobile.render()}</SettingsPageTitleContext.Provider>
            </PageEnter>
          ) : (
            <PageEnter className="space-y-4 p-3">
              <SearchBox
                value={query}
                onChange={setQuery}
                onSubmit={() => firstMatch && setSection(firstMatch.id)}
              />
              {grouped.length === 0 && <NoMatch query={query} />}
              {grouped.map((g) => (
                <div key={g.id} className="space-y-1">
                  <p className="px-2 text-[10px] font-medium uppercase tracking-wider text-neutral-500">{g.label}</p>
                  <div className="divide-y divide-neutral-800/80 overflow-hidden rounded-xl border border-neutral-800 bg-neutral-900/40">
                    {g.sections.map((s) => (
                      <button
                        key={s.id}
                        type="button"
                        onClick={() => setSection(s.id)}
                        className={cn(
                          "flex w-full items-center gap-3 px-3 py-3 text-left transition-colors duration-150",
                          "hover:bg-neutral-800/60 active:bg-neutral-800/80",
                          "focus:outline-none focus-visible:bg-neutral-800/60 focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500"
                        )}
                      >
                        <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-neutral-800 text-neutral-300">
                          {s.icon}
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="block text-sm text-neutral-100">{s.label}</span>
                          <span className="block text-xs leading-snug text-neutral-500">{s.desc}</span>
                        </span>
                        <ChevronRight size={16} className="shrink-0 text-neutral-600" />
                      </button>
                    ))}
                  </div>
                </div>
              ))}
            </PageEnter>
          )}
        </div>
      </div>
    </Modal>
  );
};

/** The mobile header's back button: finger-sized on touch, like the close button beside it. */
const HEADER_BUTTON = cn(
  "flex h-8 w-8 shrink-0 items-center justify-center rounded-md transition-colors coarse:h-10 coarse:w-10",
  "hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-800",
  "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
);

/**
 * Every field a settings page renders, finger-sized on touch screens: 16px text
 * (iOS zooms the whole page into a smaller one on focus) and 40px tall.
 */
const TOUCH_FIELDS = [
  "coarse:[&_input:not([type=checkbox]):not([type=radio]):not([type=range]):not([type=file])]:min-h-10",
  "coarse:[&_input:not([type=checkbox]):not([type=radio]):not([type=range]):not([type=file])]:text-base",
  "coarse:[&_select]:min-h-10 coarse:[&_select]:text-base coarse:[&_textarea]:text-base"
].join(" ");

const NoMatch: React.FC<{ query: string }> = ({ query }) => (
  <p className="px-2 py-3 text-xs leading-relaxed text-neutral-500 [overflow-wrap:anywhere]">
    No settings match “{query.trim()}”. Try a broader word, like “account” or “theme”.
  </p>
);

/**
 * A page arriving: a short fade-and-rise when the section changes (keyed by
 * the caller), so switching pages reads as a change rather than a jump. No
 * lasting transform — a fixed-position menu inside the page keeps the viewport
 * as its frame once the 200ms entry ends; reduced motion skips it.
 */
const PageEnter: React.FC<{ fill?: boolean; className?: string; children: React.ReactNode }> = ({
  fill,
  className,
  children
}) => (
  <div
    className={cn(
      "motion-safe:animate-[ac-row-enter_200ms_cubic-bezier(0.16,1,0.3,1)]",
      fill && "flex min-h-0 flex-1 flex-col",
      className
    )}
  >
    {children}
  </div>
);
