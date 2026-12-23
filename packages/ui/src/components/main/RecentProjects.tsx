import React from "react";
import { Clock3, Folder, LayoutGrid, PanelLeftOpen } from "lucide-react";
import { isArchivedRecent, useAppStore } from "../../store/app";
import { relativeTime } from "../../lib/relative-time";
import { cn } from "../../lib/cn";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import {
  SIDEBAR_OVERLAY_QUERY,
  showProjectsPanel,
  useSidebarCollapsed,
  useSidebarOverlayOpen,
  useSidebarView
} from "../sidebar/sidebar-view";
import { Button } from "../ui";
import { EmptyState } from "./EmptyState";

/**
 * Landing surface when no workspace is open: the daemon-owned recent-projects
 * list. Daemon-owned rather than per-browser, so the desktop app and every
 * remote client agree on it; it stays live through `recentProjects.changed`.
 *
 * Archived entries are dropped: an archived project is hidden from the sidebar
 * and reachable only through the (optionally password-gated) archived panel, so
 * a recents row must not be a second, ungated door into it.
 */
export const RecentProjects: React.FC = () => {
  const recents = useAppStore((s) => s.recentProjects);
  const openRecentProject = useAppStore((s) => s.openRecentProject);
  const setSidebarDrawer = useAppStore((s) => s.setSidebarDrawer);
  const isDesktop = useIsDesktop();
  const projects = React.useMemo(() => recents.filter((r) => !isArchivedRecent(r)), [recents]);
  // Whether the desktop sidebar's projects panel is on screen: a landscape
  // phone or a touch tablet starts it hidden (overlay mode), and a docked one
  // may have been collapsed or switched to another view.
  const overlay = useMediaQuery(SIDEBAR_OVERLAY_QUERY);
  const collapsed = useSidebarCollapsed();
  const overlayOpen = useSidebarOverlayOpen();
  const view = useSidebarView();
  const panelShown = view === "projects" && (overlay ? overlayOpen : !collapsed);

  if (projects.length === 0) {
    return (
      <EmptyState
        icon={<LayoutGrid size={40} strokeWidth={1.25} />}
        title="No workspace selected"
        description={isDesktop ? "Pick a workspace from the sidebar." : "Pick a workspace from the menu."}
        // A phone's sidebar is a closed drawer, and a desktop one may be
        // hidden: the way to it, right here.
        action={
          isDesktop && panelShown ? null : (
            <Button
              variant="outline"
              size="sm"
              onClick={() => (isDesktop ? showProjectsPanel() : setSidebarDrawer(true))}
            >
              <PanelLeftOpen size={14} aria-hidden />
              Browse workspaces
            </Button>
          )
        }
      />
    );
  }

  return (
    <div className="mx-auto flex h-full min-h-0 w-full max-w-2xl flex-col px-3 py-5 sm:px-6 sm:py-8 short:!py-3">
      <div className="mb-3 shrink-0 px-3 sm:px-0">
        <h2 className="text-sm font-medium text-neutral-200">Recent projects</h2>
        <p className="mt-0.5 text-xs text-neutral-500">
          Where you have been working, shared across every client of this server.
        </p>
      </div>
      <ul className="-mx-1 min-h-0 flex-1 space-y-0.5 overflow-y-auto overscroll-contain px-1" aria-label="Recent projects">
        {projects.map((project) => (
          <li key={project.path}>
            <button
              type="button"
              onClick={() => void openRecentProject(project)}
              title={project.path}
              className={cn(
                "group flex w-full min-w-0 items-center gap-3 rounded-lg px-3 py-2.5 text-left transition-colors",
                "hover:bg-neutral-900 active:bg-neutral-800/70",
                "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500"
              )}
            >
              <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-neutral-900 text-neutral-500 transition-colors group-hover:bg-neutral-800 group-hover:text-neutral-300">
                <Folder size={15} aria-hidden />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm text-neutral-200">{project.name}</span>
                <span className="block truncate text-[11px] text-neutral-500">{project.workspace}</span>
              </span>
              <span className="flex shrink-0 items-center gap-1 text-[11px] tabular-nums text-neutral-500">
                <Clock3 size={12} aria-hidden />
                {relativeTime(project.lastInteractedAt)}
              </span>
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
};
