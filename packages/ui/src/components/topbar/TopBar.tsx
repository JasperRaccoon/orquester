import React from "react";
import { Menu, Search, Settings, Waypoints, X } from "lucide-react";
import { ProjectSwitcher } from "./ProjectSwitcher";
import { TabStrip } from "./TabStrip";
import { TabSwitcher } from "./TabSwitcher";
import { NewTabMenu } from "./NewTabMenu";
import { ViewModeToggle } from "./ViewModeToggle";
import { UsageWidget } from "./UsageWidget";
import { openCommandPalette } from "../command-palette";
import { WindowControls } from "../layout/WindowControls";
import { IconButton } from "../ui";
import { useIsDesktop } from "../../hooks";
import { useOrquester } from "../../context/orquester-context";
import { serverViewOpen, useAppStore, useCurrentContext } from "../../store/app";
import { DevicesFleetHeader } from "../devices-fleet/DevicesFleetEntry";
import { UsageHeader } from "../usage/UsageEntry";
import { showProjectsPanel } from "../sidebar/sidebar-view";

/** The phone header's icon buttons: a full touch target, a little tighter on a 320px screen. */
const PHONE_ICON_BUTTON = "h-9 w-9 shrink-0 coarse:h-10 coarse:w-10 active:bg-neutral-800";

/**
 * Mobile-only opener for the command palette: a phone has no Ctrl+K, and the
 * palette is the reliable way to reach a session in another project from there.
 */
const CommandPaletteButton: React.FC = () => (
  <div className="app-no-drag shrink-0">
    <IconButton label="Go to session or project" className={PHONE_ICON_BUTTON} onClick={() => openCommandPalette()}>
      <Search size={17} />
    </IconButton>
  </div>
);

const SettingsButton: React.FC = () => {
  const setSettingsOpen = useAppStore((s) => s.setSettingsOpen);
  return (
    <div className="app-no-drag shrink-0">
      <IconButton label="Settings" className={PHONE_ICON_BUTTON} onClick={() => setSettingsOpen(true)}>
        <Settings size={17} />
      </IconButton>
    </div>
  );
};

/**
 * The header of the server-level Knowledge view, in place of the project's
 * switcher and tabs: its title, and the way back to the project.
 */
const KnowledgeHeader: React.FC = () => {
  const closeKnowledge = useAppStore((s) => s.closeKnowledge);
  return (
    <div className="flex min-w-0 items-center gap-1">
      <span className="flex min-w-0 items-center gap-2 px-1 text-sm font-medium text-neutral-200">
        {/* The narrowest phones keep the word whole rather than the icon. */}
        <Waypoints size={15} aria-hidden className="shrink-0 text-neutral-400 max-[359px]:hidden" />
        <span className="truncate" title="Knowledge">Knowledge</span>
      </span>
      <div className="app-no-drag shrink-0">
        <IconButton label="Close Knowledge" onClick={closeKnowledge}>
          <X size={15} />
        </IconButton>
      </div>
    </div>
  );
};

/**
 * Desktop: a single titlebar row (project switcher · tabs · new tab | usage ·
 * window controls); settings sit at the bottom of the sidebar's activity bar.
 * Mobile: a two-row header (menu · project · usage · settings) then a tab row
 * (current tab switcher · new tab); the right rail's panels are the bottom
 * section bar's (`MobileSections.tsx`). While a server-level view (Knowledge,
 * Devices, Usage) shows, its header takes the project's place and the tab row goes.
 */
export const TopBar: React.FC = () => {
  const { useTitlebar } = useOrquester();
  const isDesktop = useIsDesktop();
  const ctx = useCurrentContext();
  const setSidebarDrawer = useAppStore((s) => s.setSidebarDrawer);
  const knowledgeOpen = useAppStore((s) => s.knowledgeView.open);
  const devicesOpen = useAppStore((s) => s.devicesFleetOpen);
  const usageOpen = useAppStore((s) => s.usageViewOpen);
  const serverView = useAppStore(serverViewOpen);
  const serverHeader = knowledgeOpen ? (
    <KnowledgeHeader />
  ) : devicesOpen ? (
    <DevicesFleetHeader />
  ) : usageOpen ? (
    <UsageHeader />
  ) : null;

  if (!isDesktop) {
    return (
      <header className="flex shrink-0 flex-col border-b border-neutral-800 bg-neutral-900/60">
        <div className="flex h-11 min-w-0 items-center gap-0.5 px-1">
          <IconButton label="Open menu" className={PHONE_ICON_BUTTON} onClick={() => setSidebarDrawer(true)}>
            <Menu size={19} />
          </IconButton>
          <div className="flex min-w-0 flex-1 items-center">
            {serverHeader ? (
              serverHeader
            ) : ctx?.kind === "project" ? (
              <ProjectSwitcher shrink />
            ) : (
              <button
                type="button"
                onClick={() => setSidebarDrawer(true)}
                className="min-w-0 truncate rounded-md px-1.5 py-2 text-left text-sm text-neutral-500 transition-colors hover:text-neutral-300 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
              >
                Select a project
              </button>
            )}
          </div>
          <CommandPaletteButton />
          <div className="app-no-drag shrink-0">
            <UsageWidget compact />
          </div>
          <SettingsButton />
        </div>
        {ctx && !serverView && (
          <div className="flex h-11 min-w-0 items-center gap-2 border-t border-neutral-800 px-2">
            <TabSwitcher />
            <NewTabMenu />
          </div>
        )}
      </header>
    );
  }

  return (
    <header className="app-drag flex h-11 shrink-0 items-stretch border-b border-neutral-800 bg-neutral-900/60">
      <div className="flex min-w-0 flex-1 items-center gap-2 overflow-hidden pl-2">
        {serverHeader ? (
          serverHeader
        ) : ctx ? (
          <>
            {ctx.kind === "project" && (
              <>
                <ProjectSwitcher />
                <div className="h-4 w-px shrink-0 bg-neutral-800" />
              </>
            )}
            {/* The strip scrolls inside the room left; "+" stays put after it. */}
            <div className="flex min-w-0 items-center gap-1">
              <TabStrip />
              <NewTabMenu />
            </div>
          </>
        ) : (
          // A hidden panel (collapsed, or the overlay mode's) is one click away.
          <button
            type="button"
            onClick={showProjectsPanel}
            className="app-no-drag min-w-0 truncate rounded-md px-2 py-1 text-left text-sm text-neutral-500 transition-colors coarse:py-2.5 hover:text-neutral-300 focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
          >
            Select a project to begin
          </button>
        )}
      </div>

      <div className="flex shrink-0 items-center gap-1 pl-2 pr-1">
        {ctx?.kind === "project" && !serverView && (
          <div className="app-no-drag">
            <ViewModeToggle />
          </div>
        )}
        {/* A tablet or a phone held sideways gets this layout with no Ctrl+K:
            the palette's opener, as on the phone header. */}
        <div className="app-no-drag hidden coarse:block">
          <IconButton label="Go to session or project" onClick={() => openCommandPalette()}>
            <Search size={16} />
          </IconButton>
        </div>
        <div className="app-no-drag">
          <UsageWidget />
        </div>
        {useTitlebar && <div className="mx-1 h-4 w-px self-center bg-neutral-800" />}
        {useTitlebar && <WindowControls />}
      </div>
    </header>
  );
};
