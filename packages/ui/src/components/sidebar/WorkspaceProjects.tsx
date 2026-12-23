import React, { useEffect, useState } from "react";
import {
  Archive,
  Box,
  ClipboardCopy,
  KeyRound,
  ListTodo,
  Pencil,
  RotateCcw,
  Trash2,
  Workflow as WorkflowIcon
} from "lucide-react";
import { cn } from "../../lib/cn";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import { ConfirmDialog, ContextMenu, type ContextMenuItem } from "../ui";
import { NewItemInput } from "./NewItemInput";
import { ArchivedFooter } from "./ArchivedFooter";
import { RowActionsButton } from "./parts";
import { RepoGroupSection } from "./RepoGroupSection";
import type { NewProjectPreset } from "./NewProjectModal";
import { useAppStore } from "../../store/app";
import { copyText } from "../../lib/clipboard";
import type { ProjectSummary } from "../../types";
import type { TodoListRecord } from "@orquester/api";
import { useApi } from "../../context/orquester-context";
import { useWorkflowsLoadStatus, useWorkflowTempProjects } from "../../lib/workflows/hooks";
import { loadWorkflows } from "../../lib/workflows/store";
import { isWorkflowTempProject, looksLikeWorkflowTempProject } from "../../lib/workflows/temp-projects";
import { groupProjectsByRepo } from "../../lib/repo-groups";
import { useCollapsedRepoGroups } from "../../lib/collapsed-repo-groups";
import { useRepoIdentities } from "../../lib/repo-identities/hooks";
import { useProjectSecretFiles, useSecretFilesEnabled } from "../../lib/secret-files/hooks";
import { projectSecretBadge } from "../secret-files/drift.logic";
// boxes:
import { useProjectBox } from "../boxes/surfaces/box-data";
import { boxProjectMenu } from "../boxes/surfaces/box-surfaces.logic";
import { ProjectRowBoxBadge } from "../boxes/surfaces/BoxBadge";
import { ProjectConfigChanges } from "../boxes/surfaces/ProjectConfigChanges";
import { ApiError } from "../../lib/api-client";

/** What the sidebar is naming inline inside the open workspace, if anything. */
export type InlineCreate = "folder" | "todo" | null;

/**
 * One project row inside a workspace. The open project reads as selected: a
 * raised row with an accent bar on its left edge.
 */
export const ProjectRow: React.FC<{
  project: ProjectSummary;
  active: boolean;
  tempMarker: boolean;
  onOpen: () => void;
  onMenu?: (at: { x: number; y: number }) => void;
}> = ({ project, active, tempMarker, onOpen, onMenu }) => {
  // Secret files (spec §7): a key badge only while one of its files needs attention.
  const secretsOn = useSecretFilesEnabled();
  const secrets = useProjectSecretFiles(secretsOn ? project.path : undefined);
  const secretBadge = projectSecretBadge(secretsOn, secrets?.clone);
  // boxes: a box project's badge, struck-through name once destroyed, and its config changes.
  const boxView = useProjectBox(project.path, project.box);
  const boxDestroyed = boxView?.info.state === "destroyed";
  // Right-click, or a long press on a touch screen (iOS fires no `contextmenu`).
  const press = useLongPress((point) => onMenu?.(point));
  return (
    <>
    <div
      {...(onMenu ? press : {})}
      className={cn(
        "group relative flex items-center rounded-lg transition-colors",
        LONG_PRESS_SURFACE,
        active
          ? "bg-neutral-800 text-neutral-50"
          : "text-neutral-300 hover:bg-neutral-800/60 hover:text-neutral-100"
      )}
    >
      {active && (
        <span aria-hidden className="absolute -left-1.5 top-1/2 h-5 w-[3px] -translate-y-1/2 rounded-full bg-neutral-400" />
      )}
      <button
        type="button"
        onClick={onOpen}
        aria-current={active ? "page" : undefined}
        title={project.name}
        className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 py-1.5 text-left text-[13px] focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:py-2.5"
      >
        <Box size={15} className={cn("shrink-0", active ? "text-neutral-300" : "text-neutral-500")} />
        {/* boxes: the name keeps at least 40% of the row; the badge's detail truncates first. */}
        <span className={cn("min-w-0 flex-1 truncate", boxView && "min-w-[40%]", boxDestroyed && "text-neutral-500 line-through")}>
          {project.name}
        </span>
        {boxView ? <ProjectRowBoxBadge view={boxView} /> : null}
        {tempMarker ? (
          <span
            title="Temporary project of a workflow run"
            aria-label="Temporary project of a workflow run"
            className="shrink-0 text-neutral-500"
          >
            <WorkflowIcon size={12} aria-hidden />
          </span>
        ) : null}
        {secretBadge ? (
          <span title={secretBadge.title} aria-label={secretBadge.title} role="img" className="shrink-0 text-warn">
            <KeyRound size={12} aria-hidden />
          </span>
        ) : null}
      </button>
      {onMenu && <RowActionsButton label={`Actions for ${project.name}`} onOpen={onMenu} />}
    </div>
    {boxView ? <ProjectConfigChanges view={boxView} projectName={project.name} /> : null}
    </>
  );
};

/**
 * The open workspace's contents, under its expanded row: its projects grouped
 * by repo, then "Other projects" (no remote repo), its to-do lists and its
 * archived projects. `creating` names a new folder or to-do list inline, at
 * the top of its list. A group's "+" calls
 * `onCloneRepo` with a fresh-clone preset for the new-project modal.
 */
export const WorkspaceProjects: React.FC<{
  workspace: string;
  creating: InlineCreate;
  onCreatingDone: () => void;
  onCloneRepo?: (preset: NewProjectPreset) => void;
}> = ({ workspace, creating, onCreatingDone, onCloneRepo }) => {
  const currentProject = useAppStore((s) => s.currentProject);
  const projects = useAppStore((s) => s.projects);
  const loading = useAppStore((s) => s.projectsLoading);
  const openProject = useAppStore((s) => s.openProject);
  const createProject = useAppStore((s) => s.createProject);
  const deleteProject = useAppStore((s) => s.deleteProject);
  const setProjectArchived = useAppStore((s) => s.setProjectArchived);
  const todos = useAppStore((s) => s.todos);
  const createTodo = useAppStore((s) => s.createTodo);
  const openTodo = useAppStore((s) => s.openTodo);
  const renameTodo = useAppStore((s) => s.renameTodo);
  const deleteTodo = useAppStore((s) => s.deleteTodo);
  const [menu, setMenu] = useState<{ x: number; y: number; project: ProjectSummary } | null>(null);
  const [pendingDelete, setPendingDelete] = useState<ProjectSummary | null>(null);
  const [todoMenu, setTodoMenu] = useState<{ x: number; y: number; todo: TodoListRecord } | null>(
    null
  );
  const [renamingTodo, setRenamingTodo] = useState<TodoListRecord | null>(null);
  const [pendingTodoDelete, setPendingTodoDelete] = useState<TodoListRecord | null>(null);
  // A to-do row's menu: right-click, or a long press on a touch screen. One
  // handler for every row; the pressed row names its list.
  const todoPress = useLongPress((point, target) => {
    const id = target instanceof Element ? target.closest("[data-todo-row]")?.getAttribute("data-todo-row") : null;
    const todo = id ? todos.find((t) => t.id === id) : undefined;
    if (todo) setTodoMenu({ ...point, todo });
  });

  // Archived projects live only behind the archived entry at the bottom.
  const visibleProjects = projects.filter((p) => !p.isArchived);
  const identities = useRepoIdentities();
  const collapsedGroups = useCollapsedRepoGroups();
  const { groups, other } = groupProjectsByRepo({
    projects: visibleProjects,
    identities,
    collapsed: collapsedGroups,
    activePath: currentProject?.path ?? null
  });

  // §5.10: a workflow run's temporary project carries a small marker. The
  // workflows store is the evidence; it is asked for only when a project's
  // name looks like one and nothing loaded the workflows yet.
  const api = useApi();
  const tempProjects = useWorkflowTempProjects();
  const workflowsLoad = useWorkflowsLoadStatus();
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const anyLookalike = visibleProjects.some((p) => looksLikeWorkflowTempProject(p.name));
  useEffect(() => {
    if (connected && anyLookalike && workflowsLoad === "idle") void loadWorkflows(api);
  }, [api, connected, anyLookalike, workflowsLoad]);

  const todoLists = todos
    .filter((t) => t.scope === "workspace" && t.refKey === workspace)
    .sort((a, b) => (a.createdAt < b.createdAt ? -1 : a.createdAt > b.createdAt ? 1 : 0));

  const renderRow = (project: ProjectSummary) => (
    <ProjectRow
      key={project.path}
      project={project}
      active={project.path === currentProject?.path}
      tempMarker={isWorkflowTempProject(project, tempProjects)}
      onOpen={() => openProject(project)}
      onMenu={(at) => setMenu({ ...at, project })}
    />
  );

  // boxes: the open menu's and the pending delete's box (§8.11): a failed destroy offers
  // "Retry destroy" (the same as Delete), and the confirmation says the VM goes too.
  const menuBox = boxProjectMenu(useProjectBox(menu?.project.path, menu?.project.box)?.info);
  const deleteBox = boxProjectMenu(useProjectBox(pendingDelete?.path, pendingDelete?.box)?.info);
  const setNotice = useAppStore((s) => s.setNotice);

  const menuItems = (project: ProjectSummary): ContextMenuItem[] => [
    {
      label: "Copy Full Path",
      icon: <ClipboardCopy size={13} />,
      onClick: () => void copyText(project.path)
    },
    {
      label: "Archive",
      icon: <Archive size={13} />,
      onClick: () => void setProjectArchived(project, true)
    },
    // boxes:
    ...(menuBox.retryDestroy
      ? [
          {
            label: "Retry destroy",
            icon: <RotateCcw size={13} />,
            danger: true,
            onClick: () => setPendingDelete(project)
          }
        ]
      : []),
    {
      label: "Delete",
      icon: <Trash2 size={13} />,
      danger: true,
      onClick: () => setPendingDelete(project)
    }
  ];

  const todoMenuItems = (todo: TodoListRecord): ContextMenuItem[] => [
    {
      label: "Rename",
      icon: <Pencil size={13} />,
      onClick: () => setRenamingTodo(todo)
    },
    {
      label: "Delete",
      icon: <Trash2 size={13} />,
      danger: true,
      onClick: () => setPendingTodoDelete(todo)
    }
  ];

  return (
    <div className="space-y-px pl-6 pr-1.5">
      {creating === "folder" && (
        <NewItemInput
          placeholder="folder-name"
          onCancel={onCreatingDone}
          onSubmit={(name) => {
            onCreatingDone();
            void createProject({ source: "empty", name });
          }}
        />
      )}

      {loading && visibleProjects.length === 0 && (
        <div role="status" aria-label="Loading projects" className="space-y-1 py-1">
          <div className="h-7 animate-pulse rounded-lg bg-neutral-800/50 motion-reduce:animate-none" />
          <div className="h-7 w-3/4 animate-pulse rounded-lg bg-neutral-800/40 motion-reduce:animate-none" />
        </div>
      )}
      {!loading && visibleProjects.length === 0 && creating !== "folder" && (
        <p className="px-2 py-1.5 text-xs text-neutral-500">
          No projects yet. Add one from the Workspaces + menu.
        </p>
      )}
      {groups.length > 0 && (
        <div className="divide-y divide-neutral-800/60">
          {groups.map((group) => {
            const cloneUrl = group.cloneUrl;
            return (
              <RepoGroupSection
                key={group.repoKey}
                workspace={workspace}
                group={group}
                onClone={
                  cloneUrl && onCloneRepo
                    ? () => onCloneRepo({ kind: "clone-repo", url: cloneUrl, repoLabel: group.label })
                    : undefined
                }
              >
                {group.projects.map(renderRow)}
              </RepoGroupSection>
            );
          })}
        </div>
      )}

      {other.length > 0 && (
        <div className={cn(groups.length > 0 && "pt-1")}>
          {/* "Other" only reads right after the repo groups or above the to-do lists. */}
          {(groups.length > 0 || creating === "todo" || todoLists.length > 0) && (
            <div className="flex items-center gap-2 px-2 pb-1 pt-1.5">
              <span className="text-[10px] font-semibold uppercase tracking-wider text-neutral-500">
                Other projects
              </span>
              <span aria-hidden className="h-px flex-1 bg-neutral-800/80" />
            </div>
          )}
          <div className="space-y-px">{other.map(renderRow)}</div>
        </div>
      )}

      {(creating === "todo" || todoLists.length > 0) && (
        <div className="pt-2">
          <p className="px-2 pb-1 text-xs text-neutral-500">To-do lists</p>
          {creating === "todo" && (
            <NewItemInput
              placeholder="list-name"
              onCancel={onCreatingDone}
              onSubmit={(name) => {
                onCreatingDone();
                void createTodo("workspace", workspace, name);
              }}
            />
          )}
          {todoLists.map((todo) =>
            renamingTodo?.id === todo.id ? (
              <NewItemInput
                key={todo.id}
                placeholder="list-name"
                initialValue={todo.name}
                onCancel={() => setRenamingTodo(null)}
                onSubmit={(name) => {
                  setRenamingTodo(null);
                  void renameTodo(todo.id, name);
                }}
              />
            ) : (
              <div
                key={todo.id}
                data-todo-row={todo.id}
                {...todoPress}
                className={cn(
                  "group flex items-center rounded-lg text-neutral-300 transition-colors hover:bg-neutral-800/60 hover:text-neutral-100",
                  LONG_PRESS_SURFACE
                )}
              >
                <button
                  type="button"
                  onClick={() => openTodo(todo)}
                  title={todo.name}
                  className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2 py-1.5 text-left text-[13px] focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 coarse:py-2.5"
                >
                  <ListTodo size={15} className="shrink-0 text-neutral-500" />
                  <span className="min-w-0 flex-1 truncate">{todo.name}</span>
                </button>
                <RowActionsButton
                  label={`Actions for ${todo.name}`}
                  onOpen={(at) => setTodoMenu({ ...at, todo })}
                />
              </div>
            )
          )}
        </div>
      )}

      <div className="pt-1">
        <ArchivedFooter scope="projects" />
      </div>

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={menuItems(menu.project)}
          onClose={() => setMenu(null)}
          title={menu.project.name}
        />
      )}

      {todoMenu && (
        <ContextMenu
          x={todoMenu.x}
          y={todoMenu.y}
          items={todoMenuItems(todoMenu.todo)}
          onClose={() => setTodoMenu(null)}
          title={todoMenu.todo.name}
        />
      )}

      <ConfirmDialog
        open={pendingDelete !== null}
        title="Delete project"
        message={
          <>
            This permanently deletes <span className="font-medium text-neutral-200">{pendingDelete?.name}</span>{" "}
            and its contents from disk. This cannot be undone.
            {deleteBox.deleteNote ? <span className="mt-2 block">{deleteBox.deleteNote}</span> : null}
          </>
        }
        onCancel={() => setPendingDelete(null)}
        onConfirm={() => {
          const project = pendingDelete;
          setPendingDelete(null);
          if (project?.box) {
            // boxes: a refused destroy leaves the project in "Destroy failed" (§8.11): say why,
            // and re-read the list so the row shows it.
            void deleteProject(project).catch((error: unknown) => {
              setNotice({
                title: `Could not delete ${project.name}`,
                message:
                  error instanceof ApiError
                    ? (error.serverMessage ?? `The daemon answered ${error.status}.`)
                    : error instanceof Error
                      ? error.message
                      : String(error)
              });
              void useAppStore.getState().loadProjects();
            });
          } else if (project) {
            void deleteProject(project);
          }
        }}
      />

      <ConfirmDialog
        open={pendingTodoDelete !== null}
        title="Delete to-do list"
        message={
          <>
            Delete{" "}
            <span className="font-medium text-neutral-200">{pendingTodoDelete?.name}</span>?
          </>
        }
        onCancel={() => setPendingTodoDelete(null)}
        onConfirm={() => {
          const todo = pendingTodoDelete;
          setPendingTodoDelete(null);
          if (todo) {
            void deleteTodo(todo.id);
          }
        }}
      />
    </div>
  );
};
