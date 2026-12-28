import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, MessageCircleQuestion, X } from "lucide-react";
import { useShallow } from "zustand/react/shallow";
import { cn } from "../../lib/cn";
import { noticeOnFailure } from "../../lib/launch-notice";
import { shortAccountLabel } from "../../lib/account-label";
import { AdaptiveMenu, Badge, ConfirmDialog, DropdownItem, Glide } from "../ui";
import { LONG_PRESS_SURFACE, useLongPress } from "../../hooks/use-long-press";
import { ContextMenu, type ContextMenuItem } from "../ui/context-menu";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { isLegacyAgentTerminal } from "../../lib/session-kind";
import { WorkflowChip } from "../workflows/WorkflowChip";
import { LineageMark } from "../agent-chat/LineageMark";
import { delegatesNeedingInput } from "../../lib/agent-chat/delegates.logic";
import {
  isSessionTab,
  tabSession,
  useActiveTabId,
  useAppStore,
  useCurrentContext,
  useProjectTabs,
  type ProjectTab
} from "../../store/app";
import { canRenameTab, tabIcon, tabTitle, TabUnreadMark, useTabActions } from "./tab-parts";
import { useTabMotion } from "./use-tab-motion";

/**
 * A forked or delegated chat's mark, titled with
 * its parent's current title. Its own component, so
 * only this tab re-renders when a title changes.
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
      className="h-6 w-36 rounded bg-neutral-900 px-1.5 text-ui text-neutral-50 outline-none ring-1 ring-accent coarse:h-8 max-sm:text-base"
    />
  );
};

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
    // The list's own box, not `scrollWidth`: a tab or selection still travelling
    // to its place reaches past the end without anything being hidden there.
    const list = node.firstElementChild as HTMLElement | null;
    const width = list ? list.offsetLeft - node.offsetLeft + list.offsetWidth : 0;
    const end = node.scrollLeft + node.clientWidth < width - 1;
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
        className="flex h-7 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-xs font-medium tabular-nums text-neutral-400 transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:h-10 coarse:px-2.5"
      >
        {tabs.length}
        <ChevronDown size={13} aria-hidden />
      </span>
    }
  >
    {tabs.map((tab) => {
      const session = tabSession(tab);
      const title = tabTitle(tab);
      return (
        <DropdownItem
          key={tab.id}
          icon={tabIcon(tab, 14)}
          title={title}
          aria-current={tab.id === activeTabId ? "page" : undefined}
          className={cn(tab.id === activeTabId && "bg-neutral-800 text-neutral-50")}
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
 * The chosen tab's shape, gliding along the pane's top edge: the pane's own
 * colour and hairline, open at the foot and flared into it, so the tab and
 * what it shows are one surface. It covers the pane's 1px border (the strip
 * hangs that much over it).
 */
const TAB_SHAPE = cn(
  "rounded-b-none rounded-t-lg border border-b-0 border-neutral-800 bg-neutral-950",
  "before:absolute before:-left-2 before:bottom-0 before:h-2 before:w-2 before:rounded-br-lg before:border-b before:border-r before:border-neutral-800 before:shadow-[3px_3px_0_2px_rgb(var(--n-950))]",
  "after:absolute after:-right-2 after:bottom-0 after:h-2 after:w-2 after:rounded-bl-lg after:border-b after:border-l after:border-neutral-800 after:shadow-[-3px_3px_0_2px_rgb(var(--n-950))]"
);

/** The narrowest a title gets before the strip scrolls instead, in characters. */
const MIN_TITLE_CHARS = 7;

/**
 * Tabs for the current project — daemon sessions (drag/rename) plus file tabs.
 *
 * The active tab opens into the pane below; the shape glides to whichever is
 * chosen. However many tabs there are, the strip keeps to the room it is
 * given: tabs give up width first, then it scrolls sideways (a vertical wheel
 * scrolls it too), fades the edge where tabs hide, keeps the active tab in
 * view, and offers every tab in one menu while any is out of sight. Tabs are a
 * keyboard tablist (←/→, Home/End, Enter; F2 renames, Delete closes); a middle
 * click closes one; a long press opens a tab's menu on touch. Status and close
 * share one place at the tab's end, so pointing at a tab never moves another;
 * where nothing can hover, the active tab shows both.
 */
export const TabStrip: React.FC = () => {
  const tabs = useProjectTabs();
  const activeTabId = useActiveTabId();
  const contextKey = useCurrentContext()?.key;
  const activateTab = useAppStore((s) => s.activateTab);
  const requestCloseTab = useAppStore((s) => s.requestCloseTab);
  const renameTab = useAppStore((s) => s.renameTab);
  const renameTodo = useAppStore((s) => s.renameTodo);
  const deleteTodo = useAppStore((s) => s.deleteTodo);
  const reorderTabs = useAppStore((s) => s.reorderTabs);
  const agentAccounts = useAppStore((s) => s.agentAccounts);

  const [editingId, setEditingId] = useState<string | null>(null);
  const [dragId, setDragId] = useState<string | null>(null);
  const [overId, setOverId] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; tab: ProjectTab } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<{ todoId: string; name: string } | null>(null);
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const edges = useScrollEdges(scroller, tabs.length);
  const tabRefs = useRef(new Map<string, HTMLElement>());
  const ids = useMemo(() => tabs.map((tab) => tab.id), [tabs]);
  useTabMotion(ids, tabRefs);

  const startRename = useCallback((tab: ProjectTab) => setEditingId(tab.id), []);
  const tabActions = useTabActions({ onRename: startRename, onDeleteTodo: setConfirmDelete });

  // A long press opens the pressed tab's menu, as a right click does.
  const press = useLongPress((point, target) => {
    const id = target instanceof Element ? target.closest("[data-tab-id]")?.getAttribute("data-tab-id") : null;
    const tab = id ? tabs.find((candidate) => candidate.id === id) : undefined;
    if (tab) setMenu({ ...point, tab });
  });

  // The active tab is always on screen: a tab opened at the end of a long
  // strip, or picked from the overflow menu, scrolls into view.
  // So does the one a narrower strip (a resized window, an opened panel) would
  // hide, unless the user had scrolled away from it.
  useEffect(() => {
    if (!activeTabId || !scroller) return undefined;
    const show = () => tabRefs.current.get(activeTabId)?.scrollIntoView({ block: "nearest", inline: "nearest" });
    show();
    if (typeof ResizeObserver === "undefined") return undefined;
    const list = scroller.firstElementChild;
    const size = () => `${scroller.clientWidth}/${list?.clientWidth ?? 0}`;
    let measured = size();
    let inView = true;
    const look = () => {
      // Resized since the observer last ran (the menu of all tabs just took its
      // room): the size moved the tab, not the user.
      if (size() !== measured) return;
      const tab = tabRefs.current.get(activeTabId)?.getBoundingClientRect();
      const strip = scroller.getBoundingClientRect();
      inView = tab !== undefined && tab.left >= strip.left - 1 && tab.right <= strip.right + 1;
    };
    const observer = new ResizeObserver(() => {
      measured = size();
      if (inView) show();
    });
    scroller.addEventListener("scroll", look, { passive: true });
    observer.observe(scroller);
    if (list) observer.observe(list);
    return () => {
      scroller.removeEventListener("scroll", look);
      observer.disconnect();
    };
  }, [activeTabId, tabs.length, scroller]);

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
  // A dragged tab lands past the one it is dropped on when it comes from its left.
  const dropsAfter = dragId !== null && overId !== null && sessionIds.indexOf(dragId) < sessionIds.indexOf(overId);

  const menuItems = (tab: ProjectTab): ContextMenuItem[] => [
    ...tabActions(tab),
    { label: "Close", icon: <X size={14} />, danger: tab.type !== "todo", onClick: () => void requestCloseTab(tab.id) }
  ];

  const fade = edges.start || edges.end
    ? `linear-gradient(to right, ${edges.start ? "transparent" : "black"} 0, black ${EDGE_FADE}px, black calc(100% - ${EDGE_FADE}px), ${edges.end ? "transparent" : "black"} 100%)`
    : undefined;

  return (
    <div className="app-no-drag relative z-[1] -mb-px flex min-w-0 items-center gap-0.5 self-stretch">
      <div
        ref={setScroller}
        {...press}
        onWheel={(event) => {
          // A mouse wheel has no sideways axis: let it scroll the strip.
          if (scroller && Math.abs(event.deltaY) > Math.abs(event.deltaX)) scroller.scrollLeft += event.deltaY;
        }}
        style={fade ? { maskImage: fade, WebkitMaskImage: fade } : undefined}
        className={cn(
          "flex h-full min-w-0 overflow-x-auto overflow-y-hidden overscroll-x-contain px-2 pt-[5px]",
          "[scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
          LONG_PRESS_SURFACE
        )}
      >
        {/* Remounted per project: another project's tabs are not these ones moved. */}
        <div key={contextKey} role="tablist" aria-label="Tabs" className="relative flex h-full items-stretch gap-0.5">
          <Glide
            active={tabs.some((tab) => tab.id === activeTabId) ? `${activeTabId} ${ids.join(" ")}` : null}
            className={TAB_SHAPE}
          />
          {tabs.map((tab, index) => {
            const active = tab.id === activeTabId;
            const session = tabSession(tab);
            const isSession = session !== null;
            const canRename = canRenameTab(tab);
            const accountId = session?.accountId;
            const accountLabel = accountId
              ? shortAccountLabel(agentAccounts?.accounts.find((a) => a.id === accountId)?.label)
              : undefined;
            // A pre-chat agent terminal still reattaches until its tab is closed
            // (migration), so it says so rather than being mistaken for a chat
            // tab that failed to render. Nothing creates one any more.
            const legacy = session !== null && isLegacyAgentTerminal(session);
            const editing = editingId === tab.id;
            const title = tabTitle(tab);
            return (
              <div
                key={tab.id}
                ref={(node) => {
                  if (node) tabRefs.current.set(tab.id, node);
                  else tabRefs.current.delete(tab.id);
                }}
                data-tab-id={tab.id}
                data-glide={active ? "" : undefined}
                role="tab"
                aria-selected={active}
                tabIndex={tab.id === focusableId ? 0 : -1}
                title={title}
                draggable={isSession && !editing}
                onClick={() => activateTab(tab.id)}
                onDoubleClick={() => canRename && setEditingId(tab.id)}
                onMouseDown={(event) => {
                  // No autoscroll cursor: a middle click closes the tab. In its name field it pastes (Linux).
                  if (event.button === 1 && !editing) event.preventDefault();
                }}
                onAuxClick={(event) => {
                  if (event.button !== 1 || editing) return;
                  event.preventDefault();
                  void requestCloseTab(tab.id);
                }}
                onKeyDown={(event) => {
                  if (editing || event.target !== event.currentTarget) return;
                  if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
                    event.preventDefault();
                    focusTab(index + (event.key === "ArrowRight" ? 1 : -1));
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
                  // The foot's 6px keep the label on the bar's centre line while the shape reaches the pane.
                  "group relative isolate flex max-w-[16rem] shrink scroll-mx-6 items-center gap-1.5 pb-1.5 pl-2.5 pr-1.5 text-ui",
                  "transition-[color,opacity] duration-150 focus:outline-none",
                  // What hover and focus light up: a pill around the label, never the tab's own shape.
                  "before:absolute before:inset-x-0.5 before:bottom-[9px] before:top-[3px] before:-z-10 before:rounded-md before:transition-colors before:duration-150",
                  "focus-visible:before:ring-2 focus-visible:before:ring-inset focus-visible:before:ring-accent",
                  editing ? "shrink-0 cursor-text" : "cursor-pointer",
                  dragId === tab.id && "opacity-40",
                  active
                    ? "text-neutral-50"
                    : "text-neutral-400 can-hover:hover:text-neutral-100 can-hover:hover:before:bg-neutral-800/70"
                )}
              >
                {overId === tab.id && dragId !== tab.id && (
                  <span
                    aria-hidden
                    className={cn("absolute bottom-[9px] top-[3px] w-0.5 rounded-full bg-accent", dropsAfter ? "-right-0.5" : "-left-0.5")}
                  />
                )}
                <span className={cn("shrink-0 transition-opacity duration-150", !active && "opacity-80 group-hover:opacity-100")}>
                  {tabIcon(tab, 14)}
                </span>
                {tab.type === "desktop" && tab.desktop.box ? (
                  // boxes: this desktop runs in the project's VM.
                  <Badge
                    tone={tab.desktop.box.connected ? "neutral" : "warn"}
                    title={tab.desktop.box.connected ? "Runs in the project's VM" : "Runs in the project's VM — not connected right now"}
                  >
                    VM
                  </Badge>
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
                  // A grid, for its two natural widths: the whole title while there is
                  // room, a few characters of it when the strip must squeeze.
                  <span
                    className="grid shrink"
                    style={{ gridTemplateColumns: `minmax(${Math.min(title.length, MIN_TITLE_CHARS)}ch, max-content)` }}
                  >
                    <span className="truncate">{title}</span>
                  </span>
                )}
                {legacy ? (
                  <Badge title="A pre-chat agent terminal. It keeps running until you close it; new agent tabs open as chat.">
                    Legacy terminal
                  </Badge>
                ) : null}
                <WorkflowChip session={session} />
                {accountLabel ? (
                  <span className="max-w-[6rem] shrink-0 truncate text-xs text-neutral-500" title={`Account: ${accountLabel}`}>
                    {accountLabel}
                  </span>
                ) : null}
                <LimitedMarker session={session} />
                {tab.type === "agent-chat" ? <TabDelegateAttentionMark sessionId={tab.id} /> : null}
                <span className="relative flex h-5 min-w-5 shrink-0 items-center justify-center">
                  {session ? (
                    <span className="inline-flex transition-opacity duration-150 can-hover:group-hover:opacity-0 can-hover:group-focus-visible:opacity-0">
                      <SessionStatusDot
                        sessionId={tab.id}
                        status={session.status}
                        backgroundLiveness={session.backgroundLiveness}
                        goal={session.goal}
                      />
                    </span>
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
                    onDoubleClick={(event) => event.stopPropagation()}
                    className={cn(
                      "flex h-5 w-5 shrink-0 items-center justify-center rounded text-neutral-400 transition-[opacity,background-color,color] duration-150",
                      "can-hover:absolute can-hover:right-0 can-hover:top-0 can-hover:hover:bg-neutral-700 can-hover:hover:text-neutral-50 active:bg-neutral-700",
                      "coarse:h-8 coarse:w-8",
                      // Nothing else is shown there: an active tab without a status keeps its close in view.
                      active && !session ? "opacity-100" : "can-hover:opacity-0 can-hover:group-hover:opacity-100 can-hover:group-focus-visible:opacity-100",
                      !active && "no-hover:hidden"
                    )}
                  >
                    <X size={13} />
                  </button>
                </span>
              </div>
            );
          })}
        </div>
      </div>
      {(edges.start || edges.end) && (
        <AllTabsMenu tabs={tabs} activeTabId={activeTabId} onPick={(id) => activateTab(id)} />
      )}
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} items={menuItems(menu.tab)} title={tabTitle(menu.tab)} onClose={() => setMenu(null)} />
      )}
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
    </div>
  );
};
