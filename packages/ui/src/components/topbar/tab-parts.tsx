import React, { useCallback, useState } from "react";
import { ArrowRightLeft, Dot, FolderTree, GitBranch, Globe, ListTodo, Monitor, Pencil, PenTool, Trash2, Workflow } from "lucide-react";
import { getRegistryIcon } from "../../icons";
import { desktopTabTitle } from "../../lib/desktop-state";
import { isComposingKey } from "../../lib/ime";
import type { ContextMenuItem } from "../ui/context-menu";
import { isSessionTab, tabSession, useAppStore, useThreadUnread, type ProjectTab } from "../../store/app";

/** A tab's label as the strip and the phone's sheet show it. */
export function tabTitle(tab: ProjectTab): string {
  return isSessionTab(tab)
    ? tab.session.title
    : tab.type === "browser"
      ? tab.browser.title || "Browser"
      : tab.type === "desktop"
        ? desktopTabTitle(tab.desktop)
        : tab.title;
}

/** A tab's icon at `size` px. */
export function tabIcon(tab: ProjectTab, size: number): React.ReactNode {
  const session = tabSession(tab);
  return session ? (
    getRegistryIcon(session.kind, session.refId, size)
  ) : tab.type === "git" ? (
    <GitBranch size={size} />
  ) : tab.type === "todo" ? (
    <ListTodo size={size} />
  ) : tab.type === "workflow" ? (
    <Workflow size={size} />
  ) : tab.type === "whiteboard" ? (
    <PenTool size={size} />
  ) : tab.type === "browser" ? (
    <Globe size={size} />
  ) : tab.type === "desktop" ? (
    <Monitor size={size} />
  ) : (
    <FolderTree size={size} />
  );
}

/** Whether a tab has a name of its own to change. */
export const canRenameTab = (tab: ProjectTab): boolean => isSessionTab(tab) || tab.type === "todo";

/**
 * The unread mark: this client has not looked at the tab since its latest turn
 * finished. Deliberately separate from the status dot — needs-attention
 * is the daemon's ladder and is spent on three colours; unread is a private
 * reading mark and gets none of them.
 *
 * Its own component so only this tab re-renders when the mark flips.
 */
export const TabUnreadMark: React.FC<{ sessionId: string }> = ({ sessionId }) => {
  const unread = useThreadUnread(sessionId);
  return unread ? (
    <span aria-label="Unread" title="Finished since you last looked" className="h-1.5 w-1.5 shrink-0 rounded-full bg-neutral-200" />
  ) : null;
};

/** Inline editor shown in place of a tab's label while renaming. */
export const TabRenameInput: React.FC<{
  initial: string;
  className: string;
  onSubmit: (value: string) => void;
  onCancel: () => void;
}> = ({ initial, className, onSubmit, onCancel }) => {
  const [value, setValue] = useState(initial);
  return (
    <input
      autoFocus
      value={value}
      onChange={(event) => setValue(event.target.value)}
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      onBlur={() => onSubmit(value)}
      onKeyDown={(event) => {
        if (isComposingKey(event)) return;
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
      className={className}
    />
  );
};

/**
 * What a tab offers besides opening and closing it: the strip's context menu
 * and the phone sheet's row of actions are this one list.
 */
export function useTabActions({
  onRename,
  onDeleteTodo
}: {
  onRename: (tab: ProjectTab) => void;
  onDeleteTodo: (todo: { todoId: string; name: string }) => void;
}): (tab: ProjectTab) => ContextMenuItem[] {
  const markTabUnread = useAppStore((s) => s.markTabUnread);
  const requestContinueIn = useAppStore((s) => s.requestContinueIn);
  const revealInFileBrowser = useAppStore((s) => s.revealInFileBrowser);
  return useCallback(
    (tab) => {
      const items: ContextMenuItem[] = [];
      if (canRenameTab(tab)) {
        items.push({ label: "Rename", icon: <Pencil size={14} />, onClick: () => onRename(tab) });
      }
      if (tab.type === "agent-chat") {
        // Unread is a per-device reading mark, not the daemon's attention state,
        // so it is offered only where there is a turn to have missed.
        if (tab.session.latestTurn?.completedAt) {
          items.push({ label: "Mark unread", icon: <Dot size={14} />, onClick: () => markTabUnread(tab.id) });
        }
        // The whole conversation forked onto another agent, model or account;
        // the chat's own view opens the picker. Offered once there is a conversation to carry.
        if (tab.session.latestTurn) {
          items.push({
            label: "Continue in another agent…",
            icon: <ArrowRightLeft size={14} />,
            onClick: () => requestContinueIn(tab.id)
          });
        }
      } else if (tab.type === "todo") {
        items.push({
          label: "Delete list",
          icon: <Trash2 size={14} />,
          danger: true,
          onClick: () => onDeleteTodo({ todoId: tab.todoId, name: tab.title })
        });
      } else if (tab.type === "whiteboard") {
        items.push({ label: "Show in Files", icon: <FolderTree size={14} />, onClick: () => revealInFileBrowser(tab.path) });
      }
      return items;
    },
    [markTabUnread, onDeleteTodo, onRename, requestContinueIn, revealInFileBrowser]
  );
}
