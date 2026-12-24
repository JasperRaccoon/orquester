import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  Bot,
  ChevronLeft,
  ChevronRight,
  FileCog,
  Gauge,
  Github,
  MessageSquare,
  Mic,
  Network,
  Palette,
  Puzzle,
  Search,
  Server,
  ShieldCheck,
  SlidersHorizontal,
  Smartphone,
  Users,
  Wrench,
  X,
  type LucideIcon
} from "lucide-react";
import { cn } from "../../lib/cn";
import { Glide, Input, Kbd, Modal, ModalCloseButton } from "../ui";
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
import { SecuritySettings } from "./SecuritySettings";
import { ServerSettings } from "./ServerSettings";
import { SettingsPageTitleContext, SettingsSubviewContext, type SettingsSubview } from "./primitives";
import { UsageSettings } from "./UsageSettings";
import { VoiceSettings } from "./VoiceSettings";

type SectionId =
  | "general"
  | "appearance"
  | "chat"
  | "voice"
  | "agent-tools"
  | "agents"
  | "agent-config"
  | "accounts"
  | "usage"
  | "git-hosting"
  | "plugins"
  | "server"
  | "security"
  | "system"
  | "machines"
  | "devices";

type GroupId = "personal" | "agents" | "integrations" | "server";

/** One setting search can find: its row's name as printed on the page, plus other words for it. */
type SettingEntry = string | [name: string, words: string];

interface SectionDef {
  id: SectionId;
  group: GroupId;
  label: string;
  icon: LucideIcon;
  desc: string;
  /** Extra search terms for the page itself. */
  keywords: string[];
  /**
   * The settings on the page: search lists them and opens the page on the row.
   * One that is not on screen (a platform turned off) just opens its page.
   */
  settings?: SettingEntry[];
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
    icon: SlidersHorizontal,
    desc: "Tabs, notifications and app version",
    keywords: ["app", "window", "about", "runtime"],
    settings: [
      ["Confirm before closing a session", "tab close warning"],
      ["Run in background", "tray quit window"],
      ["Custom titlebar", "window controls frame"],
      ["Push notifications", "alerts bell test"],
      ["Desktop notifications", "alerts badge"],
      ["Connected server", "remote local connection"],
      ["Server version", "commit build"],
      ["Updates", "upgrade new version"],
      ["Reload app", "refresh cache stale"]
    ],
    render: () => <GeneralSettings />
  },
  {
    id: "appearance",
    group: "personal",
    label: "Appearance",
    icon: Palette,
    desc: "Light or dark, colours, terminal text",
    keywords: ["theme", "look"],
    settings: [
      ["Mode", "dark light system dynamic night theme"],
      ["Colour scheme", "color theme accent monochrome warm slate rose matcha dune amethyst"],
      ["Terminal text size", "font size zoom"]
    ],
    render: () => <AppearanceSettings />
  },
  {
    id: "chat",
    group: "personal",
    label: "Agent chat",
    icon: MessageSquare,
    desc: "Sending, context, resuming, usage limits",
    keywords: ["composer"],
    settings: [
      ["Enter while the agent is working", "steer queue send follow up"],
      ["List skills in the / menu", "slash commands"],
      ["Autocompact", "compaction context window limit tokens 1m threshold model"],
      ["Continue interrupted turns", "restart resume crash update"],
      ["Resume when the limit resets", "usage limit auto continue"],
      ["Switch account at the limit", "usage limit failover"],
      ["Compact idle chats", "compaction context tokens cache claude"],
      ["Short ssh names", "ssh config include alias boxes machines"]
    ],
    render: () => <ChatSettings />
  },
  {
    id: "voice",
    group: "personal",
    label: "Voice",
    icon: Mic,
    desc: "Dictate messages, microphone, language",
    keywords: ["dictation", "speech", "whisper", "transcription"],
    settings: [
      ["Dictate in chat", "microphone voice"],
      ["Speech model", "whisper nemotron"],
      ["Language", "spoken"],
      ["Microphone", "input test"],
      ["Echo cancellation", "music headphones speakers"],
      ["Shortcut", "hold toggle keyboard"],
      ["Dictionary", "spelling words"],
      ["Remove filler sounds", "umm hesitation"],
      ["Transcribe while speaking", "streaming live"],
      ["Skip silence", "filter quiet"],
      ["Use the CPU only", "gpu"]
    ],
    render: () => <VoiceSettings />
  },
  {
    id: "agents",
    group: "agents",
    label: "Harnesses",
    icon: Bot,
    desc: "Install and update the agent CLIs",
    keywords: ["agents", "install", "update", "version", "claude", "codex", "opencode", "grok", "antigravity", "agy", "cli"],
    settings: [
      ["Claude stream timeout", "stall abort minutes"],
      ["Subagent cache lifetime", "prompt cache ttl claude"]
    ],
    render: () => <AgentsSettings />
  },
  {
    id: "accounts",
    group: "agents",
    label: "Accounts",
    icon: Users,
    desc: "Claude, Codex and Grok logins",
    keywords: ["login", "credentials", "auth", "default", "reauth"],
    settings: [
      ["Sign in with Claude", "login oauth"],
      ["Sign in with ChatGPT", "login codex openai device code"],
      ["Sign in with Grok", "login xai device code"],
      ["Import a login file", "credentials auth json"]
    ],
    render: () => <AgentAccountsSettings />
  },
  {
    // Agent profiles spec §5.4: the per-agent global config editor, moved here from the rail.
    id: "agent-config",
    group: "agents",
    label: "Agent config",
    icon: FileCog,
    desc: "Each agent's own global setup",
    keywords: [
      "profile", "global", "mcp", "servers", "skills", "plugins", "marketplaces", "hooks", "commands",
      "instructions", "claude.md", "agents.md", "claude", "codex", "grok", "opencode", "import", "copy"
    ],
    fill: true,
    render: () => <AgentConfigSettings />
  },
  {
    // Unified MCP §7.6.
    id: "agent-tools",
    group: "agents",
    label: "Agent tools",
    icon: Wrench,
    desc: "What chats may do without asking",
    keywords: ["mcp", "orquester", "tools", "workflow", "desktops", "admin", "permissions"],
    settings: [["Grants", "approval revoke always allow"]],
    render: () => <AgentToolsSettings />
  },
  {
    id: "usage",
    group: "agents",
    label: "Usage",
    icon: Gauge,
    desc: "Quotas and the top-bar chip",
    keywords: ["quota", "limits", "rate", "reset", "plan"],
    settings: [
      ["Show usage in the top bar", "chip"],
      ["Chip shows", "busiest agent"],
      ["Model prices", "cost estimate"]
    ],
    render: () => <UsageSettings />
  },
  {
    id: "git-hosting",
    group: "integrations",
    label: "Git hosting",
    icon: Github,
    desc: "GitHub and Bitbucket accounts",
    keywords: ["github", "bitbucket", "data center", "token", "pat", "ssh", "key", "repo", "identity", "git"],
    render: () => <GitHostingSettings />
  },
  {
    id: "plugins",
    group: "integrations",
    label: "Plugins",
    icon: Puzzle,
    desc: "Optional features of this server",
    keywords: ["plugin", "mykg", "notes", "collections"],
    settings: [
      ["Better TS Typecheck", "typescript tsc tsrs ts-rust tsc-rs typecheck"],
      ["Excalidraw Whiteboard", "drawing diagram"],
      ["Secrets management", "secret files env vault"],
      ["Ephemeral AI VMs", "boxes blacksmith providers rent"],
      ["Knowledge Graph", "mykg notes collections"],
      ["Device simulators", "ios android"],
      ["GPT Image", "generate picture"]
    ],
    render: () => <PluginsSettings />
  },
  {
    id: "server",
    group: "server",
    label: "Server",
    icon: Server,
    desc: "Workspaces folder and remote access",
    keywords: ["daemon"],
    settings: [
      ["Workspaces directory", "folder storage root"],
      ["Remote access", "http host port password external"],
      ["Tailnet address", "tailscale https qr phone"],
      ["Shared previews", "dev server port tailscale"]
    ],
    render: () => <ServerSettings />
  },
  {
    id: "security",
    group: "server",
    label: "Security",
    icon: ShieldCheck,
    desc: "Two-step sign-in, devices, API tokens",
    keywords: ["auth"],
    settings: [
      ["Two-step sign-in", "2fa mfa authenticator totp recovery codes"],
      ["Signed-in devices", "sessions revoke sign out"],
      ["API tokens", "mcp client bearer"],
      ["Protect archived data", "password hide workspaces projects"]
    ],
    render: () => <SecuritySettings />
  },
  {
    // Tailnet machines (spec 2026-11-22 §4.1, §6): a core section — discovery needs no plugin.
    id: "machines",
    group: "server",
    label: "Machines",
    icon: Network,
    desc: "Your computers, and what agents may do there",
    keywords: ["machine", "tailnet", "tailscale", "pair", "ssh", "wake", "hidden", "visibility", "byo", "own machine"],
    render: () => <MachinesSettings />
  },
  {
    // Device simulators plugin (devices spec §10.5).
    id: "devices",
    group: "server",
    label: "Devices",
    icon: Smartphone,
    desc: "iOS simulators and Android emulators",
    keywords: ["device", "simulator", "emulator", "ios", "iphone", "ipad", "android", "pixel", "mac", "kvm", "avd"],
    settings: [
      "Android emulators",
      "iOS simulators",
      ["Let agents use devices", "tools"],
      ["Release idle devices after", "lease minutes"],
      ["Fleet (preview)", "pool rent hosts cap"]
    ],
    render: () => <DevicesSettings />
  },
  {
    id: "system",
    group: "server",
    label: "Host status",
    icon: Activity,
    desc: "CPU, memory, disk, processes, ports",
    keywords: ["system", "cpu", "memory", "ram", "disk", "storage", "processes", "ports", "kill", "resources", "agent host", "restart"],
    render: () => <HostStatusSettings />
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

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

interface SearchHit {
  section: SectionDef;
  /** The settings on it that match, by name; empty when only the page does. */
  settings: string[];
}

const nameOf = (entry: SettingEntry) => (typeof entry === "string" ? entry : entry[0]);
const wordsOf = (entry: SettingEntry) => (typeof entry === "string" ? entry : `${entry[0]} ${entry[1]}`).toLowerCase();

/** Pages and settings holding every word of the query; pages found by their own name first. */
function searchSettings(query: string): SearchHit[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const has = (text: string) => words.every((word) => text.includes(word));
  const hits = SECTIONS.flatMap((section) => {
    const settings = (section.settings ?? []).filter((entry) => has(wordsOf(entry))).map(nameOf);
    const named = has(section.label.toLowerCase());
    const page = named || has([section.label, section.desc, ...section.keywords].join(" ").toLowerCase());
    return page || settings.length > 0 ? [{ section, settings, rank: named ? 0 : settings.length > 0 ? 1 : 2 }] : [];
  });
  return hits.sort((a, b) => a.rank - b.rank);
}

/** Where Enter goes: the best page, or straight to the setting when only that was named. */
const firstTarget = (hits: SearchHit[], query: string): { id: SectionId; setting?: string } | null => {
  const best = hits[0];
  if (!best) return null;
  const named = best.section.label.toLowerCase().includes(query.trim().toLowerCase());
  return { id: best.section.id, setting: named ? undefined : best.settings[0] };
};

/** `text` with the query's words set off. */
const Matched: React.FC<{ text: string; query: string }> = ({ text, query }) => {
  const words = query.trim().split(/\s+/).filter(Boolean).map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  if (words.length === 0) return <>{text}</>;
  return (
    <>
      {text.split(new RegExp(`(${words.join("|")})`, "gi")).map((part, index) =>
        index % 2 === 1 ? (
          <span key={index} className="font-medium text-neutral-50">
            {part}
          </span>
        ) : (
          part
        )
      )}
    </>
  );
};

const FOUND_FOR_MS = 1800;
/** A page that loads its rows gets this long to show the one asked for. */
const FIND_WITHIN_MS = 4000;

/** Brings the row named `name` into view and lights it for a moment, opening the fold it is in. */
function revealSetting(root: HTMLElement, name: string): () => void {
  const wanted = name.toLowerCase();
  let row: HTMLElement | null = null;
  let light: ReturnType<typeof setTimeout> | undefined;
  const attempt = () => {
    const label = [...root.querySelectorAll<HTMLElement>("[data-setting]")].find((el) =>
      (el.textContent ?? "").trim().toLowerCase().startsWith(wanted)
    );
    if (!label) return false;
    const fold = label.closest('[data-fold="closed"]');
    fold?.querySelector<HTMLElement>("button[aria-expanded]")?.click();
    row = label.closest<HTMLElement>("[data-setting-row]") ?? label;
    row.scrollIntoView?.({ block: label.tagName === "H3" ? "start" : "center" });
    row.dataset.found = "";
    light = setTimeout(() => delete row?.dataset.found, FOUND_FOR_MS);
    return true;
  };
  if (attempt() || typeof MutationObserver === "undefined") {
    return () => {
      clearTimeout(light);
      delete row?.dataset.found;
    };
  }
  const observer = new MutationObserver(() => {
    if (attempt()) observer.disconnect();
  });
  observer.observe(root, { childList: true, subtree: true });
  const giveUp = setTimeout(() => observer.disconnect(), FIND_WITHIN_MS);
  return () => {
    observer.disconnect();
    clearTimeout(giveUp);
    clearTimeout(light);
    delete row?.dataset.found;
  };
}

/** ↓ and ↑ walk the pages (or what search found) from the search field on. */
const walkNav = (event: React.KeyboardEvent<HTMLElement>) => {
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  const stops = [...event.currentTarget.querySelectorAll<HTMLElement>("input, [data-nav-item]")];
  const at = stops.indexOf(event.target as HTMLElement);
  const next = stops[at + (event.key === "ArrowDown" ? 1 : -1)];
  if (at < 0 || !next) return;
  event.preventDefault();
  next.focus();
};

const SearchBox: React.FC<{
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  inputRef?: React.Ref<HTMLInputElement>;
}> = ({ value, onChange, onSubmit, inputRef }) => (
  <div className="relative">
    <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-neutral-500" />
    <Input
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
      className="pl-8 pr-8 [&::-webkit-search-cancel-button]:hidden"
    />
    {value ? (
      <button
        type="button"
        aria-label="Clear search"
        onClick={() => onChange("")}
        className={cn(
          "absolute right-1 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded text-neutral-500 transition-colors duration-150",
          "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
          "coarse:h-9 coarse:w-9"
        )}
      >
        <X size={13} />
      </button>
    ) : (
      <Kbd className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2">/</Kbd>
    )}
  </div>
);

/** What search found: pages, each with its matching settings under it. */
const SearchResults: React.FC<{
  hits: SearchHit[];
  query: string;
  current?: SectionId;
  onOpen: (id: SectionId, setting?: string) => void;
}> = ({ hits, query, current, onOpen }) => (
  <div className="animate-fade-in space-y-3 motion-reduce:animate-none">
    <p role="status" className="sr-only">
      {hits.length === 1 ? "1 page found" : `${hits.length} pages found`}
    </p>
    {hits.length === 0 && (
      <p className="px-2 py-3 text-xs leading-relaxed text-neutral-400 [overflow-wrap:anywhere]">
        No settings match “{query.trim()}”. Try a broader word, like “account” or “theme”.
      </p>
    )}
    {hits.map(({ section, settings }) => (
      <div key={section.id}>
        <button
          type="button"
          data-nav-item=""
          aria-current={current === section.id ? "page" : undefined}
          onClick={() => onOpen(section.id)}
          className={cn(NAV_ITEM, "text-neutral-200 can-hover:hover:bg-neutral-800/60 active:bg-neutral-800")}
        >
          <section.icon size={16} className="shrink-0 text-neutral-400" />
          <span className="min-w-0 truncate">{section.label}</span>
        </button>
        {settings.map((setting) => (
          <button
            key={setting}
            type="button"
            data-nav-item=""
            onClick={() => onOpen(section.id, setting)}
            className={cn(
              "flex w-full min-w-0 items-center rounded-md py-1.5 pl-[2.125rem] pr-2 text-left text-xs text-neutral-400 transition-colors duration-150 coarse:min-h-10",
              "can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-200 active:bg-neutral-800",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
            )}
          >
            <span className="min-w-0 [overflow-wrap:anywhere]">
              <Matched text={setting} query={query} />
            </span>
          </button>
        ))}
      </div>
    ))}
  </div>
);

const NAV_ITEM = cn(
  "relative flex h-8 w-full min-w-0 items-center gap-2.5 rounded-md px-2 text-left text-ui font-medium transition-colors duration-150 coarse:h-10",
  "[@media(not_(pointer:coarse))_and_(max-height:800px)]:h-7",
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
);

// ---------------------------------------------------------------------------
// The modal
// ---------------------------------------------------------------------------

export const SettingsModal: React.FC = () => {
  const open = useAppStore((s) => s.settingsOpen);
  const setOpen = useAppStore((s) => s.setSettingsOpen);
  const loadAgentAccounts = useAppStore((s) => s.loadAgentAccounts);
  const isDesktop = useIsDesktop();
  const requestedSection = useAppStore((s) => s.settingsSection);
  const requestedSetting = useAppStore((s) => s.settingsSetting);
  const [section, setSection] = useState<SectionId | null>(null);
  const [query, setQuery] = useState("");
  /** The setting search was asked to show; a new object each time, so asking twice works. */
  const [target, setTarget] = useState<{ setting: string } | null>(null);
  const [subview, setSubview] = useState<SettingsSubview | null>(null);
  const [scrolled, setScrolled] = useState(false);
  const searchRef = useRef<HTMLInputElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const hits = useMemo(() => searchSettings(query), [query]);
  const searching = query.trim() !== "";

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
      setTarget(null);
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
    if (requested) {
      setSection(requested.id);
      setTarget(requestedSetting !== null ? { setting: requestedSetting } : null);
    }
    useAppStore.setState({ settingsSection: null, settingsSetting: null });
  }, [open, requestedSection, requestedSetting]);

  // A new page (or a view a page opened) starts at its top, not wherever the
  // previous one was scrolled.
  useEffect(() => {
    contentRef.current?.scrollTo?.({ top: 0 });
    setScrolled(false);
  }, [section, subview?.title]);

  // After the scroll reset above: the setting search found, brought into view.
  useEffect(() => {
    if (!target || !contentRef.current) return undefined;
    return revealSetting(contentRef.current, target.setting);
  }, [target]);

  // "/" goes to the search from anywhere in the dialog that is not a field.
  useEffect(() => {
    if (!open) return undefined;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "/" || event.ctrlKey || event.metaKey || event.altKey || event.defaultPrevented) return;
      const at = event.composedPath()[0];
      if (!(at instanceof HTMLElement) || at.matches("input, textarea, select, [contenteditable='true']")) return;
      const search = searchRef.current;
      if (!search?.closest('[role="dialog"]')?.contains(at)) return;
      event.preventDefault();
      search.focus();
      search.select();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [open]);

  const close = () => setOpen(false);
  const show = useCallback(
    (id: SectionId, setting?: string) => {
      // Picking the page a view stands in for goes back to the page.
      subview?.onBack();
      setSection(id);
      setTarget(setting ? { setting } : null);
    },
    [subview]
  );
  const submitSearch = () => {
    const found = firstTarget(hits, query);
    if (found) show(found.id, found.setting);
  };

  // --- Desktop: grouped side nav + content ---
  if (isDesktop) {
    const current = findSection(section) ?? SECTIONS[0]!;
    return (
      <Modal
        open={open}
        // Escape inside a view a page opened goes back to the page first.
        onClose={subview ? subview.onBack : close}
        onBackdropClick={close}
        ariaLabel="Settings"
        // A landscape phone is "desktop" wide but under 500px tall: the dialog takes all the height there is.
        // So does a laptop-height window (≤800px), with a tighter nav, so every section shows without scrolling.
        className="h-[88dvh] max-w-6xl [@media(max-height:800px)]:h-full"
      >
        {/* The dialog is the frame; the page is a pane on it, like the app behind. */}
        <nav aria-label="Settings sections" onKeyDown={walkNav} className="flex w-52 shrink-0 flex-col lg:w-60">
          <div className="p-3 pb-2 short:pt-2">
            <SearchBox value={query} onChange={setQuery} onSubmit={submitSearch} inputRef={searchRef} />
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-3 pt-1 [scrollbar-width:thin]">
            {searching ? (
              <SearchResults hits={hits} query={query} current={current.id} onOpen={show} />
            ) : (
              <div className="relative">
                <Glide active={current.id} />
                {GROUPS.map((g, index) => (
                  <div
                    key={g.id}
                    className={cn(index > 0 && "mt-5 [@media(max-height:800px)]:mt-3 short:mt-2")}
                  >
                    <p className="px-2 pb-1 text-xs font-medium text-neutral-500">{g.label}</p>
                    {SECTIONS.filter((s) => s.group === g.id).map((s) => {
                      const active = current.id === s.id;
                      return (
                        <button
                          key={s.id}
                          type="button"
                          data-nav-item=""
                          data-glide={active ? "" : undefined}
                          aria-current={active ? "page" : undefined}
                          onClick={() => show(s.id)}
                          title={s.desc}
                          className={cn(
                            NAV_ITEM,
                            active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-100 active:text-neutral-50"
                          )}
                        >
                          <s.icon
                            size={16}
                            className={cn("shrink-0 transition-colors duration-200", active ? "text-accent" : "text-neutral-500")}
                          />
                          <span className="min-w-0 truncate">{s.label}</span>
                        </button>
                      );
                    })}
                  </div>
                ))}
              </div>
            )}
          </div>
        </nav>
        <div className="relative m-2 ml-0 flex min-w-0 flex-1 flex-col overflow-hidden rounded-xl bg-neutral-950">
          {/* Backed, so a page scrolling under it doesn't show through the button. */}
          <div className="absolute right-3 top-3 z-20 rounded-md bg-neutral-950 short:right-2 short:top-2">
            <ModalCloseButton onClose={close} />
          </div>
          <div
            ref={contentRef}
            className={cn(
              "min-h-0 flex-1 overflow-y-auto overscroll-contain px-6 pb-6 pt-6 lg:px-10 lg:pt-8 short:!px-5 short:!pb-4 short:!pt-4",
              TOUCH_FIELDS,
              current.fill && "flex flex-col"
            )}
          >
            <PageEnter key={current.id} fill={current.fill}>
              <SettingsSubviewContext.Provider value={setSubview}>{current.render()}</SettingsSubviewContext.Provider>
            </PageEnter>
          </div>
        </div>
      </Modal>
    );
  }

  // --- Mobile: category list → page with a back button ---
  const currentMobile = findSection(section);
  const back = subview ? subview.onBack : currentMobile ? () => setSection(null) : null;
  return (
    <Modal
      open={open}
      // Back (and Escape) inside a page returns to the list, like the header's
      // back arrow; from the list it closes.
      onClose={back ?? close}
      onBackdropClick={close}
      ariaLabel="Settings"
      // The whole screen, clear of the notch and the home indicator: laid over
      // the backdrop, which follows the visual viewport (the keyboard).
      className="absolute inset-0 my-0 h-full max-w-none rounded-none border-0 bg-neutral-950 pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)] pt-[env(safe-area-inset-top)] shadow-none"
    >
      <div className="flex w-full min-w-0 flex-col">
        <div
          className={cn(
            "flex h-14 shrink-0 items-center gap-1 border-b px-2 transition-colors duration-150",
            scrolled ? "border-neutral-800" : "border-transparent"
          )}
        >
          {back ? (
            <button type="button" aria-label="Back" onClick={back} className={HEADER_BUTTON}>
              <ChevronLeft size={20} />
            </button>
          ) : (
            <span className="w-2 shrink-0" />
          )}
          <h2 className={cn("min-w-0 flex-1 truncate font-semibold text-neutral-50", back ? "text-read" : "text-title")}>
            {subview?.title ?? currentMobile?.label ?? "Settings"}
          </h2>
          <button type="button" aria-label="Close" onClick={close} className={HEADER_BUTTON}>
            <X size={18} />
          </button>
        </div>

        <div
          ref={contentRef}
          onScroll={(event) => {
            // The page's own scroll only: an inner list's bubbles up here too.
            if (event.target === event.currentTarget) setScrolled(event.currentTarget.scrollTop > 4);
          }}
          className={cn("min-h-0 flex-1 overflow-y-auto overscroll-contain", TOUCH_FIELDS)}
        >
          {currentMobile ? (
            <PageEnter
              key={currentMobile.id}
              from="right"
              fill={currentMobile.fill}
              className={cn("px-4 pb-4 pt-1", currentMobile.fill && "h-full")}
            >
              <SettingsPageTitleContext.Provider value={false}>
                <SettingsSubviewContext.Provider value={setSubview}>{currentMobile.render()}</SettingsSubviewContext.Provider>
              </SettingsPageTitleContext.Provider>
            </PageEnter>
          ) : (
            <PageEnter className="space-y-6 px-4 pb-8 pt-1">
              <SearchBox value={query} onChange={setQuery} onSubmit={submitSearch} inputRef={searchRef} />
              {searching ? (
                <SearchResults hits={hits} query={query} onOpen={show} />
              ) : (
                GROUPS.map((g) => (
                  <div key={g.id}>
                    <p className="pb-1 text-xs font-medium text-neutral-500">{g.label}</p>
                    {SECTIONS.filter((s) => s.group === g.id).map((s) => (
                      <button
                        key={s.id}
                        type="button"
                        onClick={() => show(s.id)}
                        className={cn(
                          "-mx-2 flex w-[calc(100%+1rem)] items-center gap-3.5 rounded-lg px-2 py-2.5 text-left transition-colors duration-150",
                          "can-hover:hover:bg-neutral-800/50 active:bg-neutral-800/70",
                          "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
                        )}
                      >
                        <s.icon size={20} className="shrink-0 text-neutral-400" />
                        <span className="min-w-0 flex-1">
                          <span className="block text-sm font-medium text-neutral-50">{s.label}</span>
                          <span className="block text-pretty text-xs leading-snug text-neutral-400">{s.desc}</span>
                        </span>
                        <ChevronRight size={16} aria-hidden className="shrink-0 text-neutral-600" />
                      </button>
                    ))}
                  </div>
                ))
              )}
            </PageEnter>
          )}
        </div>
      </div>
    </Modal>
  );
};

/** The mobile header's buttons: finger-sized. */
const HEADER_BUTTON = cn(
  "flex h-10 w-10 shrink-0 items-center justify-center rounded-lg text-neutral-300 transition-colors duration-150",
  "can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 active:bg-neutral-800",
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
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

/**
 * A page arriving (keyed by the caller), so switching reads as a change rather
 * than a jump: it rises on a desktop; on a phone it comes in from the side it
 * was opened from. Played by script, so nothing is left holding a transform — a
 * fixed-position menu inside the page keeps the viewport as its frame.
 */
const PageEnter: React.FC<{ from?: "right"; fill?: boolean; className?: string; children: React.ReactNode }> = ({
  from,
  fill,
  className,
  children
}) => {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    ref.current?.animate?.(
      [
        { opacity: 0, transform: from === "right" ? "translateX(28px)" : "translateY(6px)" },
        { opacity: 1, transform: "none" }
      ],
      { duration: 240, easing: "cubic-bezier(0.16, 1, 0.3, 1)" }
    );
  }, [from]);
  return (
    <div ref={ref} className={cn(fill && "flex min-h-0 flex-1 flex-col", className)}>
      {children}
    </div>
  );
};
