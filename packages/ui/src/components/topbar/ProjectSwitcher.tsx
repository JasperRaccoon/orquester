import React, { useMemo } from "react";
import { Box, Check, ChevronsUpDown, Search } from "lucide-react";
import { ActivityPulse, AdaptiveMenu, DropdownEmpty, DropdownItem, DropdownLabel, DropdownSeparator, Kbd, SkeletonRows } from "../ui";
import { useAppStore } from "../../store/app";
import { cn } from "../../lib/cn";
import { shortcutKeys } from "../agent-chat/primitives/shortcut";
import { openCommandPalette } from "../command-palette";

/** What is open in each project: its tabs, and whether one of them is at work. */
function useOpenTabs(): ReadonlyMap<string, { tabs: number; working: boolean }> {
  const sessions = useAppStore((s) => s.sessions);
  const activityById = useAppStore((s) => s.activityById);
  return useMemo(() => {
    const open = new Map<string, { tabs: number; working: boolean }>();
    for (const session of sessions) {
      const at = open.get(session.projectPath) ?? { tabs: 0, working: false };
      at.tabs += 1;
      at.working ||= activityById[session.id]?.state === "working";
      open.set(session.projectPath, at);
    }
    return open;
  }, [sessions, activityById]);
}

/** The menu's rows. Mounted only while it is open, so a closed one follows no session. */
const ProjectList: React.FC = () => {
  const currentWorkspace = useAppStore((s) => s.currentWorkspace);
  const currentProject = useAppStore((s) => s.currentProject);
  const projects = useAppStore((s) => s.projects);
  const projectsLoading = useAppStore((s) => s.projectsLoading);
  const openProject = useAppStore((s) => s.openProject);
  const open = useOpenTabs();

  // Archived projects are hidden here exactly as in the sidebar's ProjectList:
  // archived means "no navigation into it, unarchive first" (spec). The store
  // keeps the full unfiltered list — other lookups depend on it.
  const visibleProjects = projects.filter((p) => !p.isArchived);

  return (
    <>
      <DropdownLabel>{currentProject?.workspace ?? currentWorkspace ?? "Workspace"}</DropdownLabel>
      {projectsLoading && visibleProjects.length === 0 && <SkeletonRows rows={3} label="Loading projects" />}
      {!projectsLoading && visibleProjects.length === 0 && <DropdownEmpty>No projects in this workspace</DropdownEmpty>}
      {visibleProjects.map((project) => {
        const current = project.path === currentProject?.path;
        const tabs = open.get(project.path);
        return (
          <DropdownItem
            key={project.path}
            title={project.name}
            aria-current={current ? "page" : undefined}
            icon={<Box size={14} className={cn(current && "text-neutral-200")} />}
            className={cn(current && "bg-neutral-800 text-neutral-50")}
            onClick={() => openProject(project)}
          >
            <span className="flex min-w-0 items-center gap-2">
              <span className="min-w-0 flex-1 truncate">{project.name}</span>
              {tabs?.working && <ActivityPulse label="An agent is working" />}
              {tabs && (
                <span className="shrink-0 text-xs tabular-nums text-neutral-500" title={`${tabs.tabs} open ${tabs.tabs === 1 ? "tab" : "tabs"}`}>
                  {tabs.tabs}
                </span>
              )}
              {current && <Check size={14} aria-hidden className="shrink-0 text-neutral-300" />}
            </span>
          </DropdownItem>
        );
      })}
      <DropdownSeparator />
      <DropdownItem icon={<Search size={14} />} onClick={() => openCommandPalette()}>
        <span className="flex min-w-0 items-center gap-2">
          <span className="min-w-0 flex-1 truncate">Go to any project…</span>
          <Kbd>{shortcutKeys("mod+k").join(" ")}</Kbd>
        </span>
      </DropdownItem>
    </>
  );
};

/**
 * Titlebar dropdown showing the active project and switching between siblings.
 * `shrink` lets the name truncate to the space left in a crowded row (the
 * phone header) instead of pushing the controls after it off screen.
 */
export const ProjectSwitcher: React.FC<{ shrink?: boolean }> = ({ shrink = false }) => {
  const currentProject = useAppStore((s) => s.currentProject);
  const trigger = (
    <span
      title={currentProject ? `${currentProject.workspace} / ${currentProject.name}` : undefined}
      className={cn(
        "flex h-7 min-w-0 items-center gap-1.5 rounded-md px-2 text-ui font-semibold text-neutral-50 transition-colors duration-150 can-hover:hover:bg-neutral-800 active:bg-neutral-800",
        shrink && "h-10 text-sm"
      )}
    >
      <span className={cn("min-w-0 truncate", !shrink && "max-w-[8rem] lg:max-w-[13rem]")}>
        {currentProject?.name ?? "No project"}
      </span>
      <ChevronsUpDown size={13} aria-hidden className="shrink-0 text-neutral-500" />
    </span>
  );

  return (
    <AdaptiveMenu title="Projects" trigger={trigger} width="w-72" triggerClassName={shrink ? "min-w-0" : "shrink-0"}>
      <ProjectList />
    </AdaptiveMenu>
  );
};
