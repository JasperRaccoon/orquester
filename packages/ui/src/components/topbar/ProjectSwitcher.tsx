import React from "react";
import { Box, Check, ChevronDown } from "lucide-react";
import { AdaptiveMenu, DropdownEmpty, DropdownItem, DropdownLabel } from "../ui";
import { useAppStore } from "../../store/app";
import { cn } from "../../lib/cn";

/**
 * Titlebar dropdown showing the active project and switching between siblings.
 * `shrink` lets the name truncate to the space left in a crowded row (the
 * phone header) instead of pushing the controls after it off screen.
 */
export const ProjectSwitcher: React.FC<{ shrink?: boolean }> = ({ shrink = false }) => {
  const currentWorkspace = useAppStore((s) => s.currentWorkspace);
  const currentProject = useAppStore((s) => s.currentProject);
  const projects = useAppStore((s) => s.projects);
  const projectsLoading = useAppStore((s) => s.projectsLoading);
  const openProject = useAppStore((s) => s.openProject);

  // Archived projects are hidden here exactly as in the sidebar's ProjectList:
  // archived means "no navigation into it, unarchive first" (spec). The store
  // keeps the full unfiltered list — other lookups depend on it.
  const visibleProjects = projects.filter((p) => !p.isArchived);

  const trigger = (
    <span
      title={currentProject ? `${currentProject.workspace} / ${currentProject.name}` : undefined}
      className={cn(
        "flex h-7 min-w-0 items-center gap-1.5 rounded-md px-2 text-sm font-medium text-neutral-100 transition-colors hover:bg-neutral-800",
        shrink && "h-9 coarse:h-10"
      )}
    >
      <Box size={14} className="shrink-0 text-neutral-500" />
      <span className={cn("min-w-0 truncate", !shrink && "max-w-[8rem] lg:max-w-[200px]")}>
        {currentProject?.name ?? "No project"}
      </span>
      <ChevronDown size={13} className="shrink-0 text-neutral-500" />
    </span>
  );

  return (
    <AdaptiveMenu title="Projects" trigger={trigger} width="w-64" triggerClassName={shrink ? "min-w-0" : "shrink-0"}>
      <DropdownLabel>{currentProject?.workspace ?? currentWorkspace ?? "Workspace"}</DropdownLabel>
      {projectsLoading && <DropdownEmpty>Loading…</DropdownEmpty>}
      {!projectsLoading && visibleProjects.length === 0 && (
        <DropdownEmpty>No projects</DropdownEmpty>
      )}
      {visibleProjects.map((project) => (
        <DropdownItem
          key={project.path}
          title={project.name}
          icon={project.path === currentProject?.path ? <Check size={14} /> : <Box size={14} />}
          onClick={() => openProject(project)}
        >
          {project.name}
        </DropdownItem>
      ))}
    </AdaptiveMenu>
  );
};
