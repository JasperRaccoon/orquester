/**
 * The right rail on a phone: no rail and no dock, but a bar of sections pinned
 * to the bottom of the app — the tab content first, then every rail panel —
 * and the section picked there shown full screen over the tab content.
 *
 * - **The bar** (`MobileSectionBar`) is in the layout flow under the tab
 *   content, like the terminal key bar, so it takes its height from the tab
 *   content instead of covering it. It hides while the on-screen keyboard is
 *   up (every row of the screen is worth more to the field being typed in),
 *   and shows at most {@link MOBILE_SECTION_BAR_MAX} items: past that, the
 *   last slot is "More", a bottom sheet listing the rest. A new panel added to
 *   `MOBILE_SECTION_ORDER` (`panels.ts`) shows up here.
 * - **A section** (`MobileSectionView`) covers the tab content inside the same
 *   row (`RightRailRow`), never replacing it in the tree: moving `MainView`
 *   would remount every tab, every terminal and chat stream with it. It is a
 *   fixed box the panel fills and scrolls inside, so nothing around it
 *   scrolls. An Insert or a Send that landed, "Jump to" and a rewind go back to
 *   the tab content (`onDelivered`), where their result is.
 * - **Keys**: the section is a keyboard surface (the chat's chords stand down
 *   for keys typed in it) and an open layer while it shows (the chat's Escape
 *   — interrupt, Esc-Esc rewind — stands down; the chat is not on screen).
 *   Escape inside it goes back to the tab content, unless something in it
 *   took the key first (the search box clearing itself stops it). The
 *   phone's Back goes back to the tab content too, from whichever section.
 */

import React from "react";
import { AppWindow, MessageSquare, MoreHorizontal, type LucideIcon } from "lucide-react";

import { useIsDesktop } from "../../hooks";
import { useBackClose } from "../../hooks/use-back-close";
import { useOpenLayer } from "../../hooks/use-open-layer";
import { useSoftKeyboardOpen } from "../../hooks/use-soft-keyboard-open";
import { cn } from "../../lib/cn";
import { isComposingKey } from "../../lib/ime";
import { KEYBOARD_SURFACE_PROPS } from "../../lib/keyboard-surfaces";
import { useCurrentContext } from "../../store/app";
import { DropdownItem } from "../ui/dropdown";
import { Glide } from "../ui/glide";
import { BottomSheet } from "../ui/sheet";
import { useActiveChatTarget } from "./chat-target";
import { setMobileSection, useMobileSection } from "./mobile-section";
import { useDevicesEnabled } from "../../lib/devices/hooks";
import { useSecretFilesEnabled } from "../../lib/secret-files/hooks";
import { useGateAttention } from "../../lib/workflows/gate-hooks";
import { useWorkflowAttention } from "../workflows/runs/WorkflowAttention";
import { MOBILE_SECTION_ORDER, RIGHT_RAIL_PANEL_REGISTRY, visibleRailPanels } from "./panels";
import type { RightRailPanelId } from "./types";

/** The most items the bar shows side by side, "More" included. */
const MOBILE_SECTION_BAR_MAX = 5;

/* ── A section, full screen ─────────────────────────────────────────────── */

export interface MobileSectionViewProps {
  section: RightRailPanelId;
  projectPath: string;
  /** Back to the tab content. */
  onLeave: () => void;
}

export const MobileSectionView: React.FC<MobileSectionViewProps> = ({
  section,
  projectPath,
  onLeave
}) => {
  const sessionId = useActiveChatTarget();
  const rootRef = React.useRef<HTMLDivElement | null>(null);
  useOpenLayer(true);

  React.useEffect(() => {
    // On `document`, like every layer's: a key the panel stopped (the search
    // box clearing itself) never gets here. Only a key typed in this section
    // (or on nothing): a modal over it — the prompt editor — owns its own.
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || isComposingKey(event)) return;
      const target = event.target;
      const inside =
        target === document.body ||
        (target instanceof Node && rootRef.current !== null && rootRef.current.contains(target));
      if (inside) onLeave();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onLeave]);

  const { Component, title } = RIGHT_RAIL_PANEL_REGISTRY[section];
  return (
    <div
      ref={rootRef}
      {...KEYBOARD_SURFACE_PROPS}
      role="region"
      aria-label={title}
      data-mobile-section={section}
      className="absolute inset-0 z-10 flex min-h-0 animate-fade-in flex-col bg-neutral-950 px-1 pt-2 text-sm motion-reduce:animate-none"
    >
      <Component sessionId={sessionId} projectPath={projectPath} variant="sheet" onDelivered={onLeave} />
    </div>
  );
};

/**
 * {@link MobileSectionView} wired to the app: a section picked, shown while
 * `projectPath` is the open project on a phone (`RightRailFrame` passes
 * `null` on a desktop viewport and without a project).
 */
export const MobileSectionOverlay: React.FC<{ projectPath: string | null }> = ({ projectPath }) => {
  const section = useMobileSection();
  const devicesOn = useDevicesEnabled();
  const secretsOn = useSecretFilesEnabled();
  const available = projectPath !== null && (section !== "device" || devicesOn) && (section !== "secrets" || secretsOn);
  React.useEffect(() => {
    // No project, no mobile bar to leave it by, or its plugin turned off:
    // close the section so it does not come back by itself later.
    if (!available) setMobileSection(null);
  }, [available]);
  // One entry for the whole visit: moving between sections keeps it, so Back
  // returns to the tab content rather than walking through every section seen.
  useBackClose(available && section !== null, leaveSection);
  if (!available || section === null || projectPath === null) return null;
  return <MobileSectionView key={section} section={section} projectPath={projectPath} onLeave={leaveSection} />;
};

function leaveSection(): void {
  setMobileSection(null);
}

/* ── The bar ────────────────────────────────────────────────────────────── */

interface BarItem {
  id: RightRailPanelId | null;
  label: string;
  title: string;
  Icon: LucideIcon;
}

export interface MobileSectionBarProps {
  /** The section showing: `null` is the tab content. */
  active: RightRailPanelId | null;
  onSelect: (section: RightRailPanelId | null) => void;
  /** The visible tab is a chat: the first item says "Chat" rather than "Tab". */
  chatTab: boolean;
  /** The sections to offer, in order (default: all of `MOBILE_SECTION_ORDER`). */
  sections?: readonly RightRailPanelId[];
  /** A dot on a section that is not showing: something in it wants the user. */
  badges?: Partial<Record<RightRailPanelId, MobileSectionBadge>>;
}

/**
 * The items of the bar, in order: the tab content, then the panels. When they
 * do not all fit, the first four and the rest behind "More".
 */
function splitSectionItems<T>(items: readonly T[]): {
  shown: T[];
  more: T[];
} {
  if (items.length <= MOBILE_SECTION_BAR_MAX) return { shown: [...items], more: [] };
  return { shown: items.slice(0, MOBILE_SECTION_BAR_MAX - 1), more: items.slice(MOBILE_SECTION_BAR_MAX - 1) };
}

const ITEM =
  "group flex min-w-0 flex-1 flex-col items-center justify-center gap-0.5 rounded-lg text-micro font-medium " +
  "transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent";

/** A section's dot: something in it wants the user (a gate waiting for them, a failed run). */
export type MobileSectionBadge = "warn" | "danger";

const BADGE_WORDS: Record<MobileSectionBadge, string> = { warn: "needs you", danger: "has a failure" };

const BarButton: React.FC<{
  label: string;
  title: string;
  Icon: BarItem["Icon"];
  active: boolean;
  onClick: () => void;
  haspopup?: boolean;
  badge?: MobileSectionBadge | null;
}> = ({ label, title, Icon, active, onClick, haspopup, badge }) => (
  <button
    type="button"
    title={badge ? `${title} — ${BADGE_WORDS[badge]}` : title}
    aria-label={badge ? `${label}, ${BADGE_WORDS[badge]}` : undefined}
    aria-current={active ? "page" : undefined}
    aria-haspopup={haspopup ? "dialog" : undefined}
    onClick={onClick}
    className={cn(ITEM, active ? "text-accent" : "text-neutral-400 can-hover:hover:text-neutral-200")}
  >
    {/* What the bar's sliding wash is measured from: it must be this span, and
        the button around it must stay unpositioned (`Glide`). */}
    <span data-glide={active ? "" : undefined} className="relative flex h-7 w-full max-w-14 items-center justify-center rounded-full">
      <span className="relative inline-flex transition-transform duration-150 ease-out group-active:scale-90 motion-reduce:group-active:scale-100">
        <Icon size={19} strokeWidth={active ? 2 : 1.75} aria-hidden />
        {badge ? (
          <span
            aria-hidden
            className={cn(
              "absolute -right-1.5 -top-1 h-2.5 w-2.5 rounded-full border-2 border-neutral-950",
              badge === "warn" ? "bg-warn" : "bg-danger"
            )}
          />
        ) : null}
      </span>
    </span>
    <span className="max-w-full truncate px-0.5 tracking-tight">{label}</span>
  </button>
);

export const MobileSectionBar: React.FC<MobileSectionBarProps> = ({
  active,
  onSelect,
  chatTab,
  sections = MOBILE_SECTION_ORDER,
  badges = {}
}) => {
  const [moreOpen, setMoreOpen] = React.useState(false);
  const closeMore = React.useCallback(() => setMoreOpen(false), []);
  const items: BarItem[] = [
    {
      id: null,
      label: chatTab ? "Chat" : "Tab",
      title: chatTab ? "Back to the chat" : "Back to the tab",
      Icon: chatTab ? MessageSquare : AppWindow
    },
    ...sections.map((id) => ({
      id,
      label: RIGHT_RAIL_PANEL_REGISTRY[id].shortTitle,
      title: RIGHT_RAIL_PANEL_REGISTRY[id].title,
      Icon: RIGHT_RAIL_PANEL_REGISTRY[id].Icon
    }))
  ];
  const { shown, more } = splitSectionItems(items);
  // A section picked from "More" shows in its slot, by name: the bar always says where the user is.
  const moreItem = more.find((item) => item.id === active) ?? null;
  const badgeOf = (id: RightRailPanelId | null): MobileSectionBadge | null =>
    id === null || id === active ? null : (badges[id] ?? null);
  const moreBadges = more.map((item) => badgeOf(item.id));
  const moreBadge = moreBadges.includes("danger") ? "danger" : moreBadges.includes("warn") ? "warn" : null;
  return (
    <nav
      aria-label="Sections"
      className="relative flex h-14 shrink-0 items-stretch gap-0.5 border-t border-neutral-800/70 bg-neutral-950 px-1 py-1 short:h-12 short:py-0"
    >
      <Glide active={moreItem ? "more" : (active ?? "tab")} className="rounded-full bg-accent-solid/15" />
      {shown.map((item) => (
        <BarButton
          key={item.id ?? "tab"}
          label={item.label}
          title={item.title}
          Icon={item.Icon}
          active={item.id === active}
          badge={badgeOf(item.id)}
          onClick={() => onSelect(item.id)}
        />
      ))}
      {more.length > 0 ? (
        <>
          <BarButton
            label={moreItem?.label ?? "More"}
            title={moreItem ? `${moreItem.title}: more sections` : "More sections"}
            Icon={moreItem?.Icon ?? MoreHorizontal}
            active={moreItem !== null}
            badge={moreBadge}
            haspopup
            onClick={() => setMoreOpen(true)}
          />
          <BottomSheet open={moreOpen} onClose={closeMore} title="More sections">
            {more.map((item) => {
              const badge = badgeOf(item.id);
              return (
                <DropdownItem
                  key={item.id ?? "tab"}
                  icon={<item.Icon size={18} aria-hidden className={item.id === active ? "text-accent" : undefined} />}
                  aria-current={item.id === active ? "page" : undefined}
                  onClick={() => onSelect(item.id)}
                  className={cn("gap-3 px-3 py-3 text-read", item.id === active && "bg-neutral-800 text-neutral-50")}
                >
                  {item.title}
                  {badge ? <span className="text-ui text-neutral-400"> {BADGE_WORDS[badge]}</span> : null}
                </DropdownItem>
              );
            })}
          </BottomSheet>
        </>
      ) : null}
    </nav>
  );
};

/**
 * {@link MobileSectionBar} wired to the app: a phone with a project open, the
 * on-screen keyboard down. The terminal key bar sits above it
 * (`AppShell`) and hides while a section covers the terminal.
 */
export const MobileSectionNav: React.FC = () => {
  const isDesktop = useIsDesktop();
  const projectOpen = useCurrentContext()?.kind === "project";
  const section = useMobileSection();
  const chatTab = useActiveChatTarget() !== null;
  const keyboardOpen = useSoftKeyboardOpen();
  // Devices: the Device section exists only while its plugin is on.
  const devicesOn = useDevicesEnabled();
  // Secrets: the section exists only while the Secrets management plugin is on.
  const secretsOn = useSecretFilesEnabled();
  const sections = React.useMemo(
    () => visibleRailPanels(MOBILE_SECTION_ORDER, { devices: devicesOn, secrets: secretsOn }),
    [devicesOn, secretsOn]
  );
  // Workflows: a failed run, or a gate waiting for the user.
  const workflowFailed = useWorkflowAttention().length > 0;
  const gateWaiting = useGateAttention().length > 0;
  const badges = React.useMemo<Partial<Record<RightRailPanelId, MobileSectionBadge>>>(
    () => (workflowFailed ? { workflows: "danger" } : gateWaiting ? { workflows: "warn" } : {}),
    [workflowFailed, gateWaiting]
  );
  if (isDesktop || !projectOpen || keyboardOpen) return null;
  return <MobileSectionBar active={section} onSelect={setMobileSection} chatTab={chatTab} sections={sections} badges={badges} />;
};
