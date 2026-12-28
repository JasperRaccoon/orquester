import React, { useCallback, useState } from "react";
import { ChevronsUpDown, Ellipsis, FolderTree, X } from "lucide-react";
import { Badge, BottomSheet, ConfirmDialog, DropdownItem, IconButton } from "../ui";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { cn } from "../../lib/cn";
import { noticeOnFailure } from "../../lib/launch-notice";
import { WorkflowChip } from "../workflows/WorkflowChip";
import { tabSession, useActiveTabId, useAppStore, useProjectTabs } from "../../store/app";
import type { ProjectTab } from "../../store/app";
import { tabIcon, tabTitle, TabUnreadMark, useTabActions } from "./tab-parts";

/** Inline editor shown in place of a tab row while renaming (touch-sized). */
const SheetRenameInput: React.FC<{
  initial: string;
  onSubmit: (value: string) => void;
  onCancel: () => void;
}> = ({ initial, onSubmit, onCancel }) => {
  const [value, setValue] = useState(initial);
  return (
    <input
      autoFocus
      value={value}
      onChange={(event) => setValue(event.target.value)}
      onBlur={() => onSubmit(value)}
      onKeyDown={(event) => {
        if (event.key === "Enter") {
          event.preventDefault();
          onSubmit(value);
        } else if (event.key === "Escape") {
          event.preventDefault();
          onCancel();
        }
      }}
      enterKeyHint="done"
      aria-label="Tab name"
      // 16px: iOS zooms the page into any smaller field.
      className="h-10 min-w-0 flex-1 rounded-md bg-neutral-950 px-2.5 text-base text-neutral-50 outline-none ring-2 ring-accent"
    />
  );
};

const TabStatus: React.FC<{ tab: ProjectTab }> = ({ tab }) => {
  const session = tabSession(tab);
  return session ? (
    <SessionStatusDot sessionId={tab.id} status={session.status} backgroundLiveness={session.backgroundLiveness} goal={session.goal} />
  ) : null;
};

/**
 * Mobile: shows the active tab and opens a bottom sheet to switch between tabs.
 * Each row closes its tab, and "⋯" unfolds what the desktop's right click
 * offers (rename, mark unread, continue elsewhere, delete a to-do list). The
 * header leaves it out while no tab is open.
 */
export const TabSwitcher: React.FC = () => {
  const tabs = useProjectTabs();
  const activeId = useActiveTabId();
  const activateTab = useAppStore((s) => s.activateTab);
  const requestCloseTab = useAppStore((s) => s.requestCloseTab);
  const renameTab = useAppStore((s) => s.renameTab);
  const renameTodo = useAppStore((s) => s.renameTodo);
  const deleteTodo = useAppStore((s) => s.deleteTodo);

  const [open, setOpen] = useState(false);
  const [unfoldedId, setUnfoldedId] = useState<string | null>(null);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<{ todoId: string; name: string } | null>(null);

  const active = tabs.find((t) => t.id === activeId);
  const close = useCallback(() => {
    setOpen(false);
    setEditingId(null);
    setUnfoldedId(null);
  }, []);
  const startRename = useCallback((tab: ProjectTab) => {
    setUnfoldedId(null);
    setEditingId(tab.id);
  }, []);
  const tabActions = useTabActions({ onRename: startRename, onDeleteTodo: setConfirmDelete });

  const submitRename = (tab: ProjectTab, value: string) => {
    setEditingId(null);
    const trimmed = value.trim();
    if (!trimmed || trimmed === tabTitle(tab)) {
      return;
    }
    if (tab.type === "todo") {
      void renameTodo(tab.todoId, value);
    } else if (tabSession(tab)) {
      void renameTab(tab.id, value);
    }
  };

  return (
    <>
      {/* Fills the row up to "+": the whole bar is the target, and the count says
          how many tabs the sheet holds. */}
      <button
        type="button"
        aria-haspopup="dialog"
        aria-label={`${active ? tabTitle(active) : "Choose a tab"} — switch tab (${tabs.length} open)`}
        className={cn(
          "app-no-drag flex h-10 min-w-0 flex-1 items-center gap-2.5 rounded-lg bg-neutral-800/70 px-3 text-sm font-medium text-neutral-50",
          "transition-colors duration-150 active:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
        )}
        onClick={() => setOpen(true)}
      >
        <span className="shrink-0">{active ? tabIcon(active, 16) : <FolderTree size={16} className="text-neutral-500" />}</span>
        <span className="min-w-0 flex-1 truncate text-left">{active ? tabTitle(active) : "Choose a tab"}</span>
        {active && <TabStatus tab={active} />}
        {tabs.length > 1 && <Badge>{tabs.length}</Badge>}
        <ChevronsUpDown size={14} aria-hidden className="shrink-0 text-neutral-500" />
      </button>
      <BottomSheet open={open} onClose={close} title={tabs.length > 1 ? `${tabs.length} tabs` : "Tabs"}>
        {tabs.map((tab) => {
          const isActive = tab.id === activeId;
          const session = tabSession(tab);
          const actions = tabActions(tab);
          const unfolded = unfoldedId === tab.id;
          if (editingId === tab.id) {
            return (
              <div key={tab.id} className="flex h-12 items-center gap-3 pl-3 pr-1">
                <span className="shrink-0">{tabIcon(tab, 18)}</span>
                <SheetRenameInput
                  initial={tabTitle(tab)}
                  onSubmit={(value) => submitRename(tab, value)}
                  onCancel={() => setEditingId(null)}
                />
              </div>
            );
          }
          return (
            <div key={tab.id} className={cn("mb-0.5 rounded-lg", isActive ? "bg-neutral-800" : unfolded && "bg-neutral-800/40")}>
              <div className="flex min-w-0 items-center pr-1">
                <button
                  type="button"
                  onClick={() => {
                    activateTab(tab.id);
                    close();
                  }}
                  aria-current={isActive ? "page" : undefined}
                  className={cn(
                    "flex h-12 min-w-0 flex-1 items-center gap-3 rounded-lg pl-3 pr-2 text-left text-read transition-colors duration-150 active:bg-neutral-700/60",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                    isActive ? "font-medium text-neutral-50" : "text-neutral-200"
                  )}
                >
                  <span className="shrink-0">{tabIcon(tab, 18)}</span>
                  {tab.type === "agent-chat" ? <TabUnreadMark sessionId={tab.id} /> : null}
                  <span className="min-w-0 flex-1 truncate">{tabTitle(tab)}</span>
                  <LimitedMarker session={session} />
                  <TabStatus tab={tab} />
                </button>
                {/* A sibling of the row, never inside it: a button cannot nest in a button. */}
                <WorkflowChip session={session} compact onOpened={close} />
                {actions.length > 0 && (
                  <IconButton
                    label={`More actions for ${tabTitle(tab)}`}
                    aria-expanded={unfolded}
                    onClick={() => setUnfoldedId(unfolded ? null : tab.id)}
                    className="h-10 w-10"
                  >
                    <Ellipsis size={18} />
                  </IconButton>
                )}
                <IconButton
                  label={`Close ${tabTitle(tab)}`}
                  className="h-10 w-10"
                  onClick={() => {
                    // ConfirmDialog (z-100) renders below this sheet (z-110), so
                    // drop the sheet when a confirm opens to surface it.
                    if (requestCloseTab(tab.id)) close();
                  }}
                >
                  <X size={17} />
                </IconButton>
              </div>
              {unfolded && (
                <div className="animate-rise pb-1 pl-9 pr-1 motion-reduce:animate-none">
                  {actions.map((action) => (
                    <DropdownItem
                      key={action.label}
                      icon={action.icon}
                      // Renaming happens in the row; everything else is done with
                      // the sheet (a dialog it opens would sit under it).
                      keepOpen={action.label === "Rename"}
                      className={cn(action.danger && "text-danger active:text-danger-300")}
                      onClick={action.onClick}
                    >
                      {action.label}
                    </DropdownItem>
                  ))}
                </div>
              )}
            </div>
          );
        })}
      </BottomSheet>
      <ConfirmDialog
        open={confirmDelete !== null}
        title="Delete to-do list"
        message={`Delete '${confirmDelete?.name ?? ""}'? This removes it on every machine.`}
        confirmLabel="Delete"
        danger
        onCancel={() => setConfirmDelete(null)}
        onConfirm={() => {
          if (confirmDelete) void noticeOnFailure(deleteTodo(confirmDelete.todoId), `Could not delete ${confirmDelete.name}`);
          setConfirmDelete(null);
        }}
      />
    </>
  );
};
