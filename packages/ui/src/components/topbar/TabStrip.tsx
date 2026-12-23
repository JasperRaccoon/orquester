import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ArrowRightLeft, ChevronDown, Dot, FolderTree, GitBranch, Globe, ListTodo, MessageCircleQuestion, Monitor, Pencil, PenTool, Trash2, Workflow, X } from "lucide-react";
import { useShallow } from "zustand/react/shallow";
import { cn } from "../../lib/cn";
import { shortAccountLabel } from "../../lib/account-label";
import { getRegistryIcon } from "../../icons";
import { AdaptiveMenu, ConfirmDialog, DropdownItem, DropdownLabel } from "../ui";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import { ContextMenu, type ContextMenuItem } from "../ui/context-menu";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { isLegacyAgentTerminal } from "../../lib/session-kind";
import { WorkflowChip } from "../workflows/WorkflowChip";
import { LineageMark } from "../agent-chat/LineageMark";
import { desktopTabTitle } from "../../lib/desktop-state";
import { delegatesNeedingInput } from "../../lib/agent-chat/delegates.logic";
import {
  isSessionTab,
  tabSession,
  useActiveTabId,
  useAppStore,
  useProjectTabs,
  useThreadUnread,
  type ProjectTab
} from "../../store/app";

/**
 * A forked or delegated chat's mark (thread lineage, spec 2026-10-14 §6),
 * titled with its parent's current title. Its own component, so only this tab
 * re-renders when a title changes.
 */
const TabLineageMark: React.FC<{ session: ReturnType<typeof tabSession> }> = ({ session }) => {
  const lineage = session?.lineage;
  const parentTitle = useAppStore((s) =>
    lineage ? s.sessions.find((candidate) => candidate.id === lineage.parentThreadId)?.title : undefined
  );
  return <LineageMark lineage={lineage} parentTitle={parentTitle} className="mr-0.5" />;
};

/**
 * A chat whose delegated task waits for its user: the parent's tab says so, so a user looking at
 * the parent sees "needs input" (its subagent strip and roster name which). The child's own tab
 * keeps its own status dot. Its own component, so only this tab re-renders.
 */
const TabDelegateAttentionMark: React.FC<{ sessionId: string }> = ({ sessionId }) => {
  const waiting = useAppStore(useShallow((s) => delegatesNeedingInput(s.sessions, sessionId).map((child) => child.title)));
  if (waiting.length === 0) {
    return null;
  }
  const label =
    waiting.length === 1
      ? `Delegated task “${waiting[0]}” needs input`
      : `${waiting.length} delegated tasks need input: ${waiting.map((title) => `“${title}”`).join(", ")}`;
  return (
    <span role="img" aria-label={label} title={label} data-delegate-attention={waiting.length} className="inline-flex shrink-0 text-warn">
      <MessageCircleQuestion size={11} strokeWidth={2} aria-hidden />
    </span>
  );
};

/**
 * The unread mark: this client has not looked at the tab since its latest turn
 * finished (§7.7). Deliberately separate from the status dot — needs-attention
 * is the daemon's ladder and is spent on three colours; unread is a private
 * reading mark and gets none of them.
 *
 * Its own component so only this tab re-renders when the mark flips.
 */
const TabUnreadMark: React.FC<{ sessionId: string }> = ({ sessionId }) => {
  const unread = useThreadUnread(sessionId);
  if (!unread) {
    return null;
  }
  return (
    <span
      aria-label="Unread"
      title="Finished since you last looked"
      className="h-1.5 w-1.5 shrink-0 rounded-full bg-neutral-300"
    />
  );
};

/** Small inline editor shown in place of a tab label while renaming. */
const TabRenameInput: React.FC<{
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
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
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
      aria-label="Tab name"
      className="h-5 w-[120px] rounded bg-neutral-900 px-1 text-xs text-neutral-100 outline-none ring-1 ring-neutral-600 focus:ring-neutral-400 coarse:h-7 max-sm:text-base"
    />
  );
};

/** A tab's label as the strip shows it. */
function tabTitle(tab: ProjectTab): string {
  return isSessionTab(tab)
    ? tab.session.title
    : tab.type === "browser"
      ? tab.browser.title || "Browser"
      : tab.type === "desktop"
        ? desktopTabTitle(tab.desktop)
        : tab.title;
}

/** A tab's icon at `size` px. */
function tabIcon(tab: ProjectTab, size: number): React.ReactNode {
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

/** Px of fade at a scrolled edge: there are more tabs that way. */
const EDGE_FADE = 20;

/**
 * The strip's scroll state: whether tabs hide past either edge. Re-read on
 * scroll and whenever the strip or its tabs change size.
 */
function useScrollEdges(node: HTMLDivElement | null, count: number): { start: boolean; end: boolean } {
  const [edges, setEdges] = useState({ start: false, end: false });
  const update = useCallback(() => {
    if (!node) return;
    const start = node.scrollLeft > 1;
    const end = node.scrollLeft + node.clientWidth < node.scrollWidth - 1;
    setEdges((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
  }, [node]);
  useLayoutEffect(() => {
    if (!node) return undefined;
    update();
    node.addEventListener("scroll", update, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    observer?.observe(node);
    for (const child of Array.from(node.children)) observer?.observe(child);
    return () => {
      node.removeEventListener("scroll", update);
      observer?.disconnect();
    };
  }, [node, update, count]);
  return edges;
}

/**
 * The strip's overflow menu: every tab of the project in one list, for when
 * they no longer fit — the strip scrolls, and this is the one-click way to a
 * tab scrolled out of sight. Shown only while some tab is hidden.
 */
const AllTabsMenu: React.FC<{ tabs: readonly ProjectTab[]; activeTabId: string | null; onPick: (id: string) => void }> = ({
  tabs,
  activeTabId,
  onPick
}) => (
  <AdaptiveMenu
    title="Tabs"
    align="right"
    width="w-72"
    trigger={
      <span
        aria-label={`All tabs (${tabs.length})`}
        title={`All tabs (${tabs.length})`}
        className="flex h-7 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-[11px] font-medium tabular-nums text-neutral-400 transition-colors hover:bg-neutral-800 hover:text-neutral-100 coarse:h-9 coarse:px-2"
      >
        {tabs.length}
        <ChevronDown size={13} aria-hidden />
      </span>
    }
  >
    <DropdownLabel>Tabs</DropdownLabel>
    {tabs.map((tab) => {
      const session = tabSession(tab);
      const title = tabTitle(tab);
      return (
        <DropdownItem
          key={tab.id}
          icon={<span className="flex h-4 w-4 items-center justify-center text-neutral-500">{tabIcon(tab, 14)}</span>}
          title={title}
          className={cn(tab.id === activeTabId && "bg-neutral-800/60 text-neutral-50")}
          onClick={() => onPick(tab.id)}
        >
          <span className="flex min-w-0 items-center gap-2">
            <span className="min-w-0 flex-1 truncate">{title}</span>
            {session ? (
              <SessionStatusDot
                sessionId={tab.id}
                status={session.status}
                backgroundLiveness={session.backgroundLiveness}
                goal={session.goal}
              />
            ) : null}
          </span>
        </DropdownItem>
      );
    })}
  </AdaptiveMenu>
);

/**
 * Tabs for the current project — daemon sessions (drag/rename) plus file tabs.
 *
 * However many tabs there are, the strip keeps to the room it is given: it
 * scrolls sideways (a vertical wheel scrolls it too), fades the edge where
 * tabs hide, keeps the active tab in view, and offers every tab in one menu
 * while any is out of sight. Tabs are a keyboard tablist (←/→, Home/End,
 * Enter; F2 renames, Delete closes); a long press opens a tab's menu on touch,
 * and the active tab's close button stays visible where nothing can hover.
 */
export const TabStrip: React.FC = () => {
  const tabs = useProjectTabs();
  const activeTabId = useActiveTabId();
  const activateTab = useAppStore((s) => s.activateTab);
  const requestCloseTab = useAppStore((s) => s.requestCloseTab);
  const revealInFileBrowser = useAppStore((s) => s.revealInFileBrowser);
  const renameTab = useAppStore((s) => s.renameTab);
  const renameTodo = useAppStore((s) => s.renameTodo);
  const deleteTodo = useAppStore((s) => s.deleteTodo);
  const reorderTabs = useAppStore((s) => s.reorderTabs);
  const markTabUnread = useAppStore((s) => s.markTabUnread);
  const requestContinueIn = useAppStore((s) => s.requestContinueIn);
  const agentAccounts = useAppStore((s) => s.agentAccounts);

  const [editingId, setEditingId] = useState<string | null>(null);
  const [dragId, setDragId] = useState<string | null>(null);
  const [overId, setOverId] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; tab: ProjectTab } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<{ todoId: string; name: string } | null>(null);
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const edges = useScrollEdges(scroller, tabs.length);
  const tabRefs = useRef(new Map<string, HTMLDivElement>());

  // A long press opens the pressed tab's menu, as a right click does.
  const press = useLongPress((point, target) => {
    const id = target instanceof Element ? target.closest("[data-tab-id]")?.getAttribute("data-tab-id") : null;
    const tab = id ? tabs.find((candidate) => candidate.id === id) : undefined;
    if (tab) setMenu({ ...point, tab });
  });

  // The active tab is always on screen: a tab opened at the end of a long
  // strip, or picked from the overflow menu, scrolls into view.
  useEffect(() => {
    if (!activeTabId) return;
    tabRefs.current.get(activeTabId)?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [activeTabId, tabs.length]);

  if (tabs.length === 0) {
    return null;
  }

  // The one tab Tab reaches: the active one (or the first, while none is).
  const focusableId = tabs.some((tab) => tab.id === activeTabId) ? activeTabId : tabs[0].id;
  const focusTab = (index: number) => {
    const tab = tabs[(index + tabs.length) % tabs.length];
    tabRefs.current.get(tab.id)?.focus();
  };

  // Both session arms reorder together: `POST /api/sessions/reorder` takes the
  // project's session ids in strip order and does not care what renders them.
  const sessionIds = tabs.filter(isSessionTab).map((t) => t.id);

  const drop = (targetId: string) => {
    const from = sessionIds.indexOf(dragId ?? "");
    const to = sessionIds.indexOf(targetId);
    setDragId(null);
    setOverId(null);
    if (from === -1 || to === -1 || from === to) {
      return;
    }
    const next = [...sessionIds];
    next.splice(from, 1);
    next.splice(to, 0, sessionIds[from]);
    void reorderTabs(next);
  };

  const menuItems = (tab: ProjectTab): ContextMenuItem[] => {
    if (isSessionTab(tab)) {
      return [
        { label: "Rename", icon: <Pencil size={13} />, onClick: () => setEditingId(tab.id) },
        // Unread is a per-device reading mark, not the daemon's attention state
        // (§7.7), so it is offered only where there is a turn to have missed.
        ...(tab.type === "agent-chat" && tab.session.latestTurn?.completedAt
          ? [
              {
                label: "Mark unread",
                icon: <Dot size={13} />,
                onClick: () => markTabUnread(tab.id)
              }
            ]
          : []),
        // Thread lineage §6: the whole conversation forked onto another agent, model or account;
        // the chat's own view opens the picker. Offered once there is a conversation to carry.
        ...(tab.type === "agent-chat" && tab.session.latestTurn
          ? [
              {
                label: "Continue in another agent…",
                icon: <ArrowRightLeft size={13} />,
                onClick: () => requestContinueIn(tab.id)
              }
            ]
          : []),
        { label: "Close", icon: <X size={13} />, danger: true, onClick: () => void requestCloseTab(tab.id) }
      ];
    }
    if (tab.type === "todo") {
      return [
        { label: "Rename", icon: <Pencil size={13} />, onClick: () => setEditingId(tab.id) },
        {
          label: "Delete list",
          icon: <Trash2 size={13} />,
          danger: true,
          onClick: () => setConfirmDelete({ todoId: tab.todoId, name: tab.title })
        },
        { label: "Close", icon: <X size={13} />, onClick: () => void requestCloseTab(tab.id) }
      ];
    }
    if (tab.type === "whiteboard") {
      return [
        { label: "Show in Files", icon: <FolderTree size={13} />, onClick: () => revealInFileBrowser(tab.path) },
        { label: "Close", icon: <X size={13} />, danger: true, onClick: () => void requestCloseTab(tab.id) }
      ];
    }
    return [{ label: "Close", icon: <X size={13} />, danger: true, onClick: () => void requestCloseTab(tab.id) }];
  };

  const fade = edges.start || edges.end
    ? `linear-gradient(to right, ${edges.start ? "transparent" : "black"} 0, black ${EDGE_FADE}px, black calc(100% - ${EDGE_FADE}px), ${edges.end ? "transparent" : "black"} 100%)`
    : undefined;

  return (
    <div className="app-no-drag flex min-w-0 items-center gap-1">
    <div
      ref={setScroller}
      role="tablist"
      aria-label="Tabs"
      {...press}
      onWheel={(event) => {
        // A mouse wheel has no sideways axis: let it scroll the strip.
        if (scroller && Math.abs(event.deltaY) > Math.abs(event.deltaX)) scroller.scrollLeft += event.deltaY;
      }}
      style={fade ? { maskImage: fade, WebkitMaskImage: fade } : undefined}
      className={cn(
        "flex min-w-0 items-center gap-1 overflow-x-auto overscroll-x-contain py-1",
        "[scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
        LONG_PRESS_SURFACE
      )}
    >
      {tabs.map((tab) => {
        const active = tab.id === activeTabId;
        const session = tabSession(tab);
        const isSession = session !== null;
        const canRename = isSession || tab.type === "todo";
        const accountId = session?.accountId;
        const accountLabel = accountId
          ? shortAccountLabel(agentAccounts?.accounts.find((a) => a.id === accountId)?.label)
          : undefined;
        // A pre-chat agent terminal still reattaches until its tab is closed
        // (§5.2 migration), so it says so rather than being mistaken for a chat
        // tab that failed to render. Nothing creates one any more.
        const legacy = session !== null && isLegacyAgentTerminal(session);
        const editing = editingId === tab.id;
        const title = tabTitle(tab);
        const icon = tabIcon(tab, 13);
        return (
          <div
            key={tab.id}
            ref={(node) => {
              if (node) tabRefs.current.set(tab.id, node);
              else tabRefs.current.delete(tab.id);
            }}
            data-tab-id={tab.id}
            role="tab"
            aria-selected={active}
            tabIndex={tab.id === focusableId ? 0 : -1}
            title={title}
            draggable={isSession && !editing}
            onClick={() => activateTab(tab.id)}
            onDoubleClick={() => canRename && setEditingId(tab.id)}
            onKeyDown={(event) => {
              if (editing || event.target !== event.currentTarget) return;
              const at = tabs.indexOf(tab);
              if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
                event.preventDefault();
                focusTab(at + (event.key === "ArrowRight" ? 1 : -1));
              } else if (event.key === "Home" || event.key === "End") {
                event.preventDefault();
                focusTab(event.key === "Home" ? 0 : tabs.length - 1);
              } else if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                activateTab(tab.id);
              } else if (event.key === "F2" && canRename) {
                event.preventDefault();
                setEditingId(tab.id);
              } else if (event.key === "Delete") {
                event.preventDefault();
                void requestCloseTab(tab.id);
              } else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                event.preventDefault();
                const r = event.currentTarget.getBoundingClientRect();
                setMenu({ x: r.left, y: r.bottom + 4, tab });
              }
            }}
            onDragStart={() => isSession && setDragId(tab.id)}
            onDragEnd={() => {
              setDragId(null);
              setOverId(null);
            }}
            onDragOver={(event) => {
              if (isSession && dragId) {
                event.preventDefault();
                if (overId !== tab.id) setOverId(tab.id);
              }
            }}
            onDrop={(event) => {
              if (isSession && dragId) {
                event.preventDefault();
                drop(tab.id);
              }
            }}
            className={cn(
              "group flex h-7 max-w-[15rem] shrink-0 items-center gap-1.5 rounded-md pl-2 pr-1 text-xs coarse:h-9",
              "transition-colors duration-150 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-neutral-500",
              editing ? "cursor-text" : "cursor-pointer",
              dragId === tab.id && "opacity-50",
              overId === tab.id && dragId !== tab.id && "ring-1 ring-neutral-500",
              active
                ? "bg-neutral-800 text-neutral-100"
                : "text-neutral-400 hover:bg-neutral-800/60 hover:text-neutral-200"
            )}
          >
            <span className="shrink-0 text-neutral-500">{icon}</span>
            {tab.type === "desktop" && tab.desktop.box ? (
              // boxes: this desktop runs in the project's VM.
              <span
                title={tab.desktop.box.connected ? "Runs in the project's VM" : "Runs in the project's VM — not connected right now"}
                className={cn(
                  "rounded px-1 text-[9px] font-medium leading-4",
                  tab.desktop.box.connected ? "bg-neutral-700/70 text-neutral-300" : "bg-warn-soft/40 text-warn"
                )}
              >
                VM
              </span>
            ) : null}
            {tab.type === "agent-chat" ? <TabLineageMark session={session} /> : null}
            {tab.type === "agent-chat" ? <TabUnreadMark sessionId={tab.id} /> : null}
            {editing ? (
              <TabRenameInput
                initial={title}
                onSubmit={(value) => {
                  setEditingId(null);
                  if (value.trim() !== title) {
                    if (tab.type === "todo") {
                      void renameTodo(tab.todoId, value);
                    } else if (isSession) {
                      void renameTab(tab.id, value);
                    }
                  }
                }}
                onCancel={() => setEditingId(null)}
              />
            ) : (
              <span className="min-w-0 max-w-[140px] truncate">{title}</span>
            )}
            {legacy ? (
              <span
                className="ml-1 shrink-0 rounded bg-neutral-800 px-1 text-[10px] text-neutral-500"
                title="A pre-chat agent terminal. It keeps running until you close it; new agent tabs open as chat."
              >
                legacy terminal
              </span>
            ) : null}
            <WorkflowChip session={session} className="ml-1" />
            {accountLabel ? (
              <span className="ml-1 max-w-[6rem] shrink-0 truncate rounded bg-neutral-800 px-1 text-[10px] text-neutral-400" title={accountLabel}>
                {accountLabel}
              </span>
            ) : null}
            <LimitedMarker session={session} className="ml-1" />
            {tab.type === "agent-chat" ? <TabDelegateAttentionMark sessionId={tab.id} /> : null}
            {session ? (
              <SessionStatusDot
                sessionId={tab.id}
                status={session.status}
                backgroundLiveness={session.backgroundLiveness}
                goal={session.goal}
                className="ml-0.5"
              />
            ) : null}
            <button
              type="button"
              aria-label={`Close ${title}`}
              title="Close tab"
              tabIndex={-1}
              onClick={(event) => {
                event.stopPropagation();
                void requestCloseTab(tab.id);
              }}
              className={cn(
                "flex h-4 w-4 shrink-0 items-center justify-center rounded text-neutral-500 transition-[opacity,background-color,color] duration-150 hover:bg-neutral-700 hover:text-neutral-100 coarse:-mr-0.5 coarse:h-8 coarse:w-8",
                // Hover reveals it where a pointer can hover; the active tab always
                // shows its own, and nothing hides it where nothing can hover.
                active
                  ? "opacity-100"
                  : "opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100 no-hover:hidden"
              )}
            >
              <X size={12} />
            </button>
          </div>
        );
      })}
    </div>
      {(edges.start || edges.end) && (
        <AllTabsMenu tabs={tabs} activeTabId={activeTabId} onPick={(id) => activateTab(id)} />
      )}
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} items={menuItems(menu.tab)} onClose={() => setMenu(null)} />
      )}
      <ConfirmDialog
        open={confirmDelete !== null}
        title="Delete to-do list"
        message={`Delete '${confirmDelete?.name ?? ""}'? This removes it on every machine.`}
        confirmLabel="Delete"
        danger
        onCancel={() => setConfirmDelete(null)}
        onConfirm={() => {
          if (confirmDelete) void deleteTodo(confirmDelete.todoId);
          setConfirmDelete(null);
        }}
      />
    </div>
  );
};
