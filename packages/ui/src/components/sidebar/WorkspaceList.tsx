import React, { useMemo, useState } from "react";
import {
  Archive,
  Box,
  ChevronRight,
  ClipboardCopy,
  FolderPlus,
  ListTodo,
  Plus,
  Trash2
} from "lucide-react";
import { cn } from "../../lib/cn";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import {
  AdaptiveMenu,
  Button,
  ConfirmDialog,
  ContextMenu,
  DropdownItem,
  DropdownSeparator,
  IconButton,
  Skeleton,
  type ContextMenuItem
} from "../ui";
import { useAppStore } from "../../store/app";
import { copyText } from "../../lib/clipboard";
import { noticeOnFailure } from "../../lib/launch-notice";
import type { WorkspaceSummary } from "@orquester/api";
import { ArchivedFooter } from "./ArchivedFooter";
import { Count, ROW, ROW_BUTTON, ROW_ICON, ROW_IDLE, ROW_ROOM_COUNTED, ROW_TRAILING, RowActions, RowActionsButton, SectionHeader } from "./parts";
import { Unfold } from "./unfold";
import { WorkspaceProjects, type InlineCreate } from "./WorkspaceProjects";
import type { NewProjectPreset } from "./NewProjectModal";

/** Something to create inside a workspace, from its menu or the Workspaces "+". */
export type WorkspaceCreateKind = "project" | "folder" | "todo";

export interface WorkspaceListProps {
  /** A folder or to-do list being named inline in the open workspace. */
  inlineCreate: InlineCreate;
  onInlineCreateDone: () => void;
  /** Create something in `workspace` (opening it first when it is not the open one). */
  onCreate: (kind: WorkspaceCreateKind, workspace: string) => void;
  /** A repo group's "+": a fresh clone of that repo into `workspace`. */
  onCloneRepo?: (workspace: string, preset: NewProjectPreset) => void;
  onNewWorkspace: () => void;
}

/**
 * The workspaces, as an accordion: each row expands in place to its projects
 * and to-do lists. The expanded row is the open workspace (`currentWorkspace`)
 * — opening another collapses it, and collapsing it closes it — so the tree
 * never shows a project list the store does not hold.
 *
 * The header's "+" opens the "New" menu: a project, folder or to-do list in
 * the open workspace, or a new workspace.
 */
export const WorkspaceList: React.FC<WorkspaceListProps> = ({
  inlineCreate,
  onInlineCreateDone,
  onCreate,
  onCloneRepo,
  onNewWorkspace
}) => {
  const workspaces = useAppStore((s) => s.workspaces);
  const loading = useAppStore((s) => s.workspacesLoading || s.connectionStatus === "connecting");
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const signedOut = useAppStore((s) => s.authRequired || s.authPrompt !== null);
  const accounts = useAppStore((s) => s.accounts);
  const currentWorkspace = useAppStore((s) => s.currentWorkspace);
  const openWorkspace = useAppStore((s) => s.openWorkspace);
  const closeWorkspace = useAppStore((s) => s.closeWorkspace);
  const deleteWorkspace = useAppStore((s) => s.deleteWorkspace);
  const setWorkspaceArchived = useAppStore((s) => s.setWorkspaceArchived);

  const [menu, setMenu] = useState<{ x: number; y: number; workspace: WorkspaceSummary } | null>(null);
  // A workspace row's menu: right-click, or a long press on a touch screen
  // (iOS fires no `contextmenu`). One handler for every row; the pressed row
  // names its workspace.
  const press = useLongPress((point, target) => {
    const name = target instanceof Element ? target.closest("[data-workspace-row]")?.getAttribute("data-workspace-row") : null;
    const workspace = name ? workspaces.find((w) => w.name === name) : undefined;
    if (workspace) setMenu({ ...point, workspace });
  });
  const [pendingDelete, setPendingDelete] = useState<WorkspaceSummary | null>(null);

  // Archived workspaces live only behind the archived entry at the bottom.
  const visibleWorkspaces = workspaces.filter((w) => !w.isArchived);

  // id → label, for rendering the bound account on each row.
  const accountLabel = useMemo(() => {
    const map = new Map(accounts.map((a) => [a.id, a.label] as const));
    return (id?: string | null) => (id ? map.get(id) ?? null : null);
  }, [accounts]);

  const menuItems = (workspace: WorkspaceSummary): ContextMenuItem[] => [
    {
      label: "New project",
      icon: <Box size={13} />,
      onClick: () => onCreate("project", workspace.name)
    },
    {
      label: "New folder",
      icon: <FolderPlus size={13} />,
      onClick: () => onCreate("folder", workspace.name)
    },
    {
      label: "New to-do list",
      icon: <ListTodo size={13} />,
      onClick: () => onCreate("todo", workspace.name)
    },
    {
      label: "Copy full path",
      icon: <ClipboardCopy size={13} />,
      onClick: () => void copyText(workspace.path)
    },
    {
      label: "Archive",
      icon: <Archive size={13} />,
      onClick: () => void noticeOnFailure(setWorkspaceArchived(workspace.name, true), `Could not archive ${workspace.name}`)
    },
    {
      label: "Delete",
      icon: <Trash2 size={13} />,
      danger: true,
      onClick: () => setPendingDelete(workspace)
    }
  ];

  return (
    <section aria-label="Workspaces" className="space-y-px">
      <SectionHeader
        title="Workspaces"
        count={visibleWorkspaces.length > 0 ? <Count>{visibleWorkspaces.length}</Count> : null}
      >
        {connected || visibleWorkspaces.length > 0 ? (
          <AdaptiveMenu
            trigger={
              <IconButton label="New" className="h-6 w-6 rounded coarse:w-9">
                <Plus size={15} />
              </IconButton>
            }
            align="right"
            width="w-48"
            title="New"
          >
            {currentWorkspace && (
              <>
                <DropdownItem icon={<Box size={14} />} onClick={() => onCreate("project", currentWorkspace)}>
                  New project
                </DropdownItem>
                <DropdownItem icon={<FolderPlus size={14} />} onClick={() => onCreate("folder", currentWorkspace)}>
                  New folder
                </DropdownItem>
                <DropdownItem icon={<ListTodo size={14} />} onClick={() => onCreate("todo", currentWorkspace)}>
                  New to-do list
                </DropdownItem>
                <DropdownSeparator />
              </>
            )}
            <DropdownItem icon={<FolderPlus size={14} />} onClick={onNewWorkspace}>
              New workspace
            </DropdownItem>
          </AdaptiveMenu>
        ) : null}
      </SectionHeader>

      {loading && visibleWorkspaces.length === 0 && (
        <div role="status" aria-label="Loading workspaces" className="animate-pulse space-y-1 px-2 py-1 motion-reduce:animate-none">
          {["w-2/5", "w-3/5"].map((width) => (
            <div key={width} className="flex h-7 items-center gap-2.5">
              <Skeleton className="h-4 w-4 shrink-0" />
              <Skeleton className={width} />
            </div>
          ))}
        </div>
      )}
      {/* Without the server nobody knows whether there are any. */}
      {!loading && !connected && visibleWorkspaces.length === 0 && (
        <p className="px-2 pt-0.5 text-xs text-neutral-500">
          {signedOut ? "Sign in to see your workspaces." : "They come back when the server answers."}
        </p>
      )}
      {!loading && connected && visibleWorkspaces.length === 0 && (
        <div className="space-y-2.5 px-2 pt-0.5">
          <p className="text-xs text-neutral-500">A workspace is a folder of projects that share a git account.</p>
          <Button size="sm" variant="secondary" onClick={onNewWorkspace}>
            <FolderPlus size={14} aria-hidden />
            Create your first workspace
          </Button>
        </div>
      )}
      {visibleWorkspaces.map((workspace) => {
        const label = accountLabel(workspace.gitAccountId);
        const isOpen = workspace.name === currentWorkspace;
        // Visible projects only — archived rows are hidden from the list this
        // count sits next to, so counting them would promise rows the user
        // cannot see.
        const count = Math.max(0, workspace.projectCount - (workspace.archivedProjectCount ?? 0));
        return (
          <div key={workspace.path}>
            <div data-workspace-row={workspace.name} {...press} className={cn(ROW, LONG_PRESS_SURFACE, ROW_IDLE, isOpen && "text-neutral-100")}>
              <button
                type="button"
                aria-expanded={isOpen}
                onClick={() => (isOpen ? closeWorkspace() : void openWorkspace(workspace.name))}
                title={workspace.name}
                className={cn(ROW_BUTTON, ROW_ROOM_COUNTED, "h-8 font-medium coarse:h-11")}
              >
                <span className={cn(ROW_ICON, "text-neutral-500 can-hover:group-hover:text-neutral-300")}>
                  <ChevronRight
                    size={14}
                    aria-hidden
                    className={cn(
                      "transition-transform duration-200 ease-out-expo motion-reduce:transition-none",
                      isOpen && "rotate-90"
                    )}
                  />
                </span>
                <span className="min-w-0 flex-1 truncate">{workspace.name}</span>
                {label && (
                  <span
                    className={cn("min-w-0 max-w-[40%] truncate text-micro font-normal text-neutral-500", ROW_TRAILING)}
                    title={`git account: ${label}`}
                  >
                    {label}
                  </span>
                )}
                <Count className={ROW_TRAILING}>{count}</Count>
              </button>
              <RowActions>
                <RowActionsButton
                  label={`Actions for ${workspace.name}`}
                  onOpen={(at) => setMenu({ ...at, workspace })}
                />
              </RowActions>
            </div>

            <Unfold open={isOpen}>
              <WorkspaceProjects
                workspace={workspace.name}
                creating={inlineCreate}
                onCreatingDone={onInlineCreateDone}
                onNewProject={() => onCreate("project", workspace.name)}
                onCloneRepo={onCloneRepo && ((preset) => onCloneRepo(workspace.name, preset))}
              />
            </Unfold>
          </div>
        );
      })}

      <ArchivedFooter scope="workspaces" />

      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={menuItems(menu.workspace)}
          onClose={() => setMenu(null)}
          title={menu.workspace.name}
        />
      )}

      <ConfirmDialog
        open={pendingDelete !== null}
        title="Delete workspace"
        confirmText={pendingDelete?.name}
        message={
          <>
            This permanently deletes <span className="font-medium text-neutral-200">{pendingDelete?.name}</span>{" "}
            and all of its projects from disk. This cannot be undone. Type the workspace name to confirm.
          </>
        }
        onCancel={() => setPendingDelete(null)}
        onConfirm={() => {
          const name = pendingDelete?.name;
          setPendingDelete(null);
          if (name) {
            void noticeOnFailure(deleteWorkspace(name), `Could not delete ${name}`);
          }
        }}
      />
    </section>
  );
};
