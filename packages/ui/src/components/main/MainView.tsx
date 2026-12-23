import React from "react";
import { FolderTree, GitBranch, Globe, ListTodo, Maximize2, Monitor, PenTool, Workflow, X } from "lucide-react";
import { cn } from "../../lib/cn";
import { HomeView } from "./HomeView";
import { ProjectOverview } from "./ProjectOverview";
import { desktopTabTitle } from "../../lib/desktop-state";
import { getRegistryIcon } from "../../icons";
import { SessionStatusDot } from "../ui/session-status-dot";
import { LimitedMarker } from "../ui/limited-marker";
import { IconButton, ResizeHandle } from "../ui";
import { LazyBoundary, LoadingPane, lazyNamed } from "../ui/lazy";
import { useIsDesktop, useRegistry } from "../../hooks";
import { useBackClose } from "../../hooks/use-back-close";
import { useElementWidth } from "../../hooks/use-element-width";
import type { GridTracks } from "../../lib/panel-sizes";
import { AgentChatView } from "../agent-chat";
import { ChatLoadingScreen } from "../agent-chat/ChatLoadingScreen";
import { SecretFilesProjectBar } from "../secret-files/SecretFilesProjectBar";
import { activeChatSessionIdFor, holdActiveChatTab, setActiveChatTab } from "../../lib/agent-chat-active-tab";
import {
  isSessionTab,
  tabSession,
  useActiveTabId,
  serverViewOpen,
  useAppStore,
  useCurrentContext,
  useGridTracks,
  useProjectTabs,
  useViewMode,
  type ProjectTab
} from "../../store/app";

// The Knowledge view (and its graph library) loads the first time it opens, never with the app.
const KnowledgeView = React.lazy(() => import("../knowledge/KnowledgeView"));
// The Devices fleet view likewise.
const DevicesFleetView = React.lazy(() => import("../devices-fleet/DevicesFleetView"));
// The Usage view likewise.
const UsageView = React.lazy(() => import("../usage/UsageView"));
// Every other tab but the agent chat loads with the first tab of its kind: the
// terminal (xterm), the file browser (CodeMirror, the PDF and Parquet
// viewers), the workflow editor (React Flow), the remote desktop (noVNC)… An
// agent chat — the first paint on a phone — never waits on them.
const TerminalView = lazyNamed(() => import("../terminal/TerminalView"), "TerminalView");
const FileBrowser = lazyNamed(() => import("../files/FileBrowser"), "FileBrowser");
const GitView = lazyNamed(() => import("../git/GitView"), "GitView");
const TodoView = lazyNamed(() => import("../todo/TodoView"), "TodoView");
const WorkflowEditorTab = lazyNamed(() => import("../workflows/WorkflowEditorTab"), "WorkflowEditorTab");
const WhiteboardView = lazyNamed(() => import("../whiteboard/WhiteboardView"), "WhiteboardView");
const BrowserView = lazyNamed(() => import("../browser/BrowserView"), "BrowserView");
const DesktopView = lazyNamed(() => import("../desktop/DesktopView"), "DesktopView");

/** Icon shown in a grid-cell header — mirrors the tab strip. */
function cellIcon(tab: ProjectTab): React.ReactNode {
  const session = tabSession(tab);
  return session ? (
    getRegistryIcon(session.kind, session.refId, 13)
  ) : tab.type === "git" ? (
    <GitBranch size={13} />
  ) : tab.type === "todo" ? (
    <ListTodo size={13} />
  ) : tab.type === "workflow" ? (
    <Workflow size={13} />
  ) : tab.type === "whiteboard" ? (
    <PenTool size={13} />
  ) : tab.type === "browser" ? (
    <Globe size={13} />
  ) : tab.type === "desktop" ? (
    <Monitor size={13} />
  ) : (
    <FolderTree size={13} />
  );
}

function cellTitle(tab: ProjectTab): string {
  if (isSessionTab(tab)) {
    return tab.session.title;
  }
  return tab.type === "browser"
    ? tab.browser.title || "Browser"
    : tab.type === "desktop"
      ? desktopTabTitle(tab.desktop)
      : tab.title;
}

/** The frame showing between two grid cells, and around them (px). */
const GRID_GAP = 6;
/** The smallest cell a chat or a terminal is still usable in (px); the grid scrolls rather than go below it. */
const GRID_MIN_COL = 320;
const GRID_MIN_ROW = 320;

/** How many usable columns fit side by side in the grid's scroller (its padding included). */
const columnsThatFit = (width: number): number =>
  Math.max(1, Math.floor((width - GRID_GAP) / (GRID_MIN_COL + GRID_GAP)));

/** Grid columns for a tab count: 1→1, 2-4→2, 5-9→3, 10+→4 (capped), never more than fit. */
function gridColumns(count: number, fit: number): number {
  return Math.min(4, fit, Math.max(1, Math.ceil(Math.sqrt(count))));
}

/**
 * Positive fraction weights for one grid axis: the persisted array when it
 * matches the current track count, else uniform (the load layer already dropped
 * non-finite/≤0 values, so a length match is the only render-time check needed).
 */
function trackWeights(stored: number[] | undefined, count: number): number[] {
  if (stored && stored.length === count) {
    return stored;
  }
  return Array.from({ length: count }, () => 1);
}

/** A weight array is "uniform" only if every entry is exactly equal (drags never are). */
function isUniform(weights: number[]): boolean {
  return weights.every((w) => w === weights[0]);
}

/**
 * Main panel: the current project's tabs (or the landing view), or a
 * server-level view (Knowledge, the Devices fleet, Usage) over them while one is
 * open. The project side stays mounted under it, only hidden and inactive, so
 * leaving it finds every terminal and chat as it was.
 */
export const MainView: React.FC = () => {
  const serverView = useAppStore(serverViewOpen);
  return (
    <main className="relative flex min-h-0 flex-1 flex-col overflow-hidden bg-neutral-950">
      <ProjectMain hidden={serverView} />
      <KnowledgeMain />
      <DevicesFleetMain />
      <UsageMain />
    </main>
  );
};

/**
 * The Devices fleet view, mounted only while it shows: closing it stops every
 * thumbnail poll, and its state lives in the devices store anyway.
 */
const DevicesFleetMain: React.FC = () => {
  const open = useAppStore((s) => s.devicesFleetOpen);
  const connectionId = useAppStore((s) => s.activeConnectionId);
  const closeDevicesFleet = useAppStore((s) => s.closeDevicesFleet);
  // A phone's Back goes back to the project, like leaving any full-screen layer.
  useBackClose(open, closeDevicesFleet);
  if (!open) return null;
  return (
    <div className="flex min-h-0 w-full flex-1 flex-col">
      <LazyBoundary>
        <React.Suspense fallback={<LoadingPane label="Opening the device fleet…" />}>
          <DevicesFleetView key={connectionId ?? ""} />
        </React.Suspense>
      </LazyBoundary>
    </div>
  );
};

/**
 * The Usage view, mounted only while it shows (its poll stops with it), and
 * keyed by the connection: one daemon's figures never show under another.
 */
const UsageMain: React.FC = () => {
  const open = useAppStore((s) => s.usageViewOpen);
  const connectionId = useAppStore((s) => s.activeConnectionId);
  const closeUsageView = useAppStore((s) => s.closeUsageView);
  // A phone's Back goes back to the project, like leaving any full-screen layer.
  useBackClose(open, closeUsageView);
  if (!open) return null;
  return (
    <div className="flex min-h-0 w-full flex-1 flex-col">
      <LazyBoundary>
        <React.Suspense fallback={<LoadingPane label="Opening usage…" />}>
          <UsageView key={connectionId ?? ""} />
        </React.Suspense>
      </LazyBoundary>
    </div>
  );
};

/**
 * The Knowledge view, mounted from its first opening for the connected daemon
 * on (its graph, selection and filters survive a close, as a tab's did) and
 * `active` only while it shows. A connection switch drops it; it mounts again,
 * fresh, when it next opens.
 */
const KnowledgeMain: React.FC = () => {
  const open = useAppStore((s) => s.knowledgeView.open);
  const focus = useAppStore((s) => s.knowledgeView.focus);
  const connectionId = useAppStore((s) => s.activeConnectionId);
  const closeKnowledge = useAppStore((s) => s.closeKnowledge);
  // A phone's Back goes back to the project, like leaving any full-screen layer.
  useBackClose(open, closeKnowledge);
  const [openedFor, setOpenedFor] = React.useState<string | null | undefined>(open ? connectionId : undefined);
  if (open && openedFor !== connectionId) setOpenedFor(connectionId);
  if (!open && openedFor !== connectionId) return null;
  return (
    <div className={cn("min-h-0 w-full flex-1 flex-col", open ? "flex" : "hidden")}>
      <LazyBoundary>
        <React.Suspense fallback={<LoadingPane label="Opening the knowledge…" />}>
          <KnowledgeView key={connectionId ?? ""} focus={focus} active={open} />
        </React.Suspense>
      </LazyBoundary>
    </div>
  );
};

/**
 * The project side of the main panel. Every tab of the current project is kept
 * mounted (terminal output streams stay open): tab view shows only the active
 * one, grid view lays them all out at once. Both modes share one render tree —
 * only classes/styles change — so toggling never tears a terminal (xterm +
 * output stream) down. `hidden` (a server-level view is showing) hides it the
 * same way, with no tab active or showing.
 */
const ProjectMain: React.FC<{ hidden: boolean }> = ({ hidden }) => {
  const ctx = useCurrentContext();
  const tabs = useProjectTabs();
  const activeId = useActiveTabId();
  const viewMode = useViewMode();
  const isDesktop = useIsDesktop();
  const gridTracks = useGridTracks();
  const gridRef = React.useRef<HTMLDivElement | null>(null);
  const [scrollerRef, fitColumns] = useElementWidth<HTMLDivElement, number>(columnsThatFit);
  const activateTab = useAppStore((s) => s.activateTab);
  const requestCloseTab = useAppStore((s) => s.requestCloseTab);
  const setViewMode = useAppStore((s) => s.setViewMode);
  const openLaunchDialog = useAppStore((s) => s.openLaunchDialog);
  const openingChat = useAppStore((s) => s.openingChat);
  const registry = useRegistry();

  // Grid is a desktop-only layout; a persisted "grid" falls back to tab view on
  // narrow viewports (the toggle isn't shown there either). A workspace context
  // never has a project, so useViewMode() returns "tabs" there — grid stays off.
  const grid = isDesktop && viewMode === "grid";

  // Publish which chat tab is on screen. Every tab stays mounted (see the
  // comment on the render tree below), so each chat tab carries its own
  // `window`/`document` keyboard listeners; without this they would all act on
  // one chord and dispatch turns and answers to threads the user cannot see.
  // This is the one layer that knows, so it is the one layer that says.
  const activeChatSessionId = React.useMemo(
    () => (hidden ? null : activeChatSessionIdFor(tabs, activeId)),
    [hidden, tabs, activeId]
  );
  React.useEffect(() => holdActiveChatTab(activeChatSessionId), [activeChatSessionId]);
  // Unmounting the whole main view (signing out, switching daemon) leaves no
  // visible chat tab, so nothing should keep the keyboard.
  React.useEffect(() => () => setActiveChatTab(null), []);

  // Nothing to work in yet: no project, or a workspace with no to-do list open.
  // One branch for both, so opening a workspace from Home keeps Home mounted.
  if (!ctx || (ctx.kind === "workspace" && tabs.length === 0)) {
    return (
      <div className={cn("min-h-0 flex-1 overflow-hidden", hidden && "hidden")}>
        <HomeView />
      </div>
    );
  }

  // A past conversation being opened in this project: the loading screen
  // covers the main view until its tab exists (the tab then carries on with
  // its own), so the list it was picked from cannot be clicked again.
  const openingOverlay =
    openingChat && ctx.kind === "project" && openingChat.projectPath === ctx.project.path ? (
      <ChatLoadingScreen
        className="absolute inset-0 z-20"
        title={openingChat.title}
        agentRefId={openingChat.refId}
        agentName={registry.agents.find((a) => a.id === openingChat.refId)?.name ?? openingChat.refId}
        stage={{ kind: "opening" }}
      />
    ) : null;

  if (tabs.length === 0) {
    return (
      <div className={cn("relative min-h-0 flex-1 flex-col overflow-hidden", hidden ? "hidden" : "flex")}>
        {openingOverlay}
        <SecretFilesProjectBar />
        <div className="min-h-0 flex-1">
          {ctx.kind === "project" ? <ProjectOverview projectPath={ctx.project.path} /> : null}
        </div>
      </div>
    );
  }

  const projectPath = ctx.kind === "project" ? ctx.project.path : "";
  const columns = gridColumns(tabs.length, fitColumns ?? 4);
  const rowCount = Math.ceil(tabs.length / columns);
  // The last cell takes what is left of its row, so the grid has no hole.
  const lastRowCells = tabs.length - (rowCount - 1) * columns;
  // Explicit fraction weights per axis (uniform when unset or count-mismatched).
  // These drive both the CSS templates and the overlay divider geometry, so a
  // live drag (which writes new weights to the store) re-renders both in sync.
  const colWeights = trackWeights(gridTracks?.cols, columns);
  const rowWeights = trackWeights(gridTracks?.rows, rowCount);
  const colTotal = colWeights.reduce((a, b) => a + b, 0);
  const rowTotal = rowWeights.reduce((a, b) => a + b, 0);
  const colTemplate = colWeights.map((w) => `minmax(0, ${w}fr)`).join(" ");
  const rowTemplate = rowWeights.map((w) => `minmax(0, ${w}fr)`).join(" ");

  // Fractional offsets (0..1) of the interior track boundaries. Rendered via a
  // calc() that folds in the gap budget: CSS grid sizes fr tracks from
  // (container − (n−1) gaps) then inserts a gap between each pair, so the middle
  // of a gap sits at `trackFraction·(100% − totalGap) + priorGaps + gap/2`. Fewer than
  // `count − 1` entries when a single column/row leaves no interior boundary.
  const colBoundaries: { i: number; frac: number }[] = [];
  for (let i = 0, acc = 0; i < columns - 1; i++) {
    acc += colWeights[i];
    colBoundaries.push({ i, frac: acc / colTotal });
  }
  const rowBoundaries: { i: number; frac: number }[] = [];
  for (let i = 0, acc = 0; i < rowCount - 1; i++) {
    acc += rowWeights[i];
    rowBoundaries.push({ i, frac: acc / rowTotal });
  }

  /**
   * Build the drag wiring for the divider between track `i` and `i+1` on one
   * axis. Weight is shifted only between those two adjacent tracks (their px sum
   * is preserved), so every other track — and thus this divider's left/top edge
   * — stays put across the per-frame re-renders a live drag triggers. Sizes flow
   * through the store live (persist=false) and land in localStorage on release.
   */
  const dividerProps = (axis: "col" | "row", i: number) => {
    const vertical = axis === "col";
    const count = vertical ? columns : rowCount;
    const minPx = vertical ? GRID_MIN_COL : GRID_MIN_ROW;
    // Live container extent + adjacent-track px geometry, recomputed each call
    // from the CURRENT store weights (never a stale render closure) so two
    // simultaneous drags — on either axis or on different pairs of the same
    // axis — always compose against fresh geometry instead of clobbering.
    const geom = () => {
      const stored = useAppStore.getState().gridTracksByProject[projectPath];
      const weights = vertical
        ? trackWeights(stored?.cols, columns)
        : trackWeights(stored?.rows, rowCount);
      const total = weights.reduce((a, b) => a + b, 0);
      const rect = gridRef.current?.getBoundingClientRect();
      const rectSize = rect ? (vertical ? rect.width : rect.height) : 0;
      // Subtract the gap budget ((count−1)·gap) so px sums match the space
      // CSS actually distributes to the fr tracks (the clamp mins line up too).
      const extent = Math.max(0, rectSize - (count - 1) * GRID_GAP);
      const px = weights.map((w) => (total > 0 ? (w / total) * extent : 0));
      let leftEdge = 0;
      for (let k = 0; k < i; k++) {
        leftEdge += px[k];
      }
      return { extent, px, leftEdge, combined: px[i] + px[i + 1] };
    };
    // Clamp a proposed boundary position into the valid range for the geometry
    // `g`. When the two adjacent tracks together can't hold two min-sized tracks,
    // no boundary honors both mins (the min/max bounds cross), so pin the divider
    // at its current position instead of collapsing a track below min. Otherwise
    // the result lands in [leftEdge+minPx, leftEdge+combined-minPx], so both
    // resulting tracks are ≥ minPx (and thus positive).
    const clampBoundary = (next: number, g: ReturnType<typeof geom>): number => {
      if (g.combined < 2 * minPx) {
        return g.leftEdge + g.px[i];
      }
      return Math.max(g.leftEdge + minPx, Math.min(g.leftEdge + g.combined - minPx, next));
    };
    const write = (next: number, persist: boolean) => {
      const g = geom();
      // Freeze when the pair can't hold two min-sized tracks: any split would put
      // one track below its min, and `combined - sizeA` could even go negative,
      // which renders as `minmax(0, -Nfr)` (an invalid <flex>) and drops the whole
      // grid template until reload.
      if (g.extent <= 0 || g.combined < 2 * minPx) {
        return;
      }
      // Re-clamp `next` against THIS write's fresh geometry — never trust the
      // caller's value. `onResize`/`onCommit` may fire with a `next` computed
      // against older geometry (e.g. tab-count/container change mid-drag with no
      // subsequent pointermove to re-clamp it), so sanitizing here — the single
      // write choke point — guarantees no code path ever persists a track below
      // its min or a negative weight, regardless of geometry shifts.
      const sizeA = clampBoundary(next, g) - g.leftEdge;
      const track = [...g.px];
      track[i] = sizeA;
      track[i + 1] = g.combined - sizeA;
      // Mutate only this divider's two adjacent tracks; the rest of this axis
      // comes from `g.px` (fresh) and the OTHER axis is read fresh from the store
      // — never a render closure — so a concurrent drag on the other divider or
      // axis is preserved rather than overwritten with a stale value.
      const stored = useAppStore.getState().gridTracksByProject[projectPath];
      const other = vertical
        ? trackWeights(stored?.rows, rowCount)
        : trackWeights(stored?.cols, columns);
      const tracks: GridTracks = vertical
        ? { cols: track, rows: other }
        : { cols: other, rows: track };
      useAppStore.getState().setGridTracks(projectPath, tracks, persist);
    };
    return {
      orientation: vertical ? ("vertical" as const) : ("horizontal" as const),
      getCurrent: () => {
        const { leftEdge, px } = geom();
        return leftEdge + px[i];
      },
      clamp: (next: number) => clampBoundary(next, geom()),
      onResize: (next: number) => write(next, false),
      onCommit: (next: number) => write(next, true),
      // Double-click resets THIS axis only: preserve the other axis unless it is
      // also uniform/absent, in which case drop the whole entry (uniform × 2).
      onReset: () => {
        const state = useAppStore.getState();
        const cur = state.gridTracksByProject[projectPath];
        const other = vertical ? cur?.rows : cur?.cols;
        const otherLen = vertical ? rowCount : columns;
        const keepOther = other && other.length === otherLen && !isUniform(other) ? other : null;
        if (!keepOther) {
          state.resetGridTracks(projectPath);
          return;
        }
        const uniform = Array.from({ length: vertical ? columns : rowCount }, () => 1);
        state.setGridTracks(
          projectPath,
          vertical ? { cols: uniform, rows: keepOther } : { cols: keepOther, rows: uniform },
          true
        );
      }
    };
  };

  return (
    <div className={cn("relative min-h-0 flex-1 flex-col overflow-hidden", hidden ? "hidden" : "flex")}>
      {openingOverlay}
      {/* The open project's secret-file drift, above every tab (or the grid). */}
      <SecretFilesProjectBar />
      {/* In grid view the pane becomes frame and each tab a small pane on it;
          more tabs than fit at a usable size scroll. The same two boxes in tab
          view, so a toggle never remounts a tab. */}
      <div
        ref={scrollerRef}
        className={cn(
          "min-h-0 w-full flex-1",
          grid ? "overflow-y-auto overscroll-contain bg-neutral-900/60 p-1.5" : "overflow-hidden"
        )}
      >
        <div
          ref={gridRef}
          className={cn("h-full w-full", grid && "relative grid")}
          style={
            grid
              ? {
                  gridTemplateColumns: colTemplate,
                  gridTemplateRows: rowTemplate,
                  gap: GRID_GAP,
                  minHeight: rowCount * GRID_MIN_ROW + (rowCount - 1) * GRID_GAP
                }
              : undefined
          }
        >
          {tabs.map((tab, index) => {
            // Under the Knowledge view no tab is active or showing.
            const active = !hidden && tab.id === activeId;
            const show = !hidden && (grid || active); // tab view: only active; grid: every cell
            const stretch = grid && index === tabs.length - 1 && lastRowCells < columns;
            return (
              <div
                key={tab.id}
                onClick={grid ? () => activateTab(tab.id) : undefined}
                data-grid-cell={grid ? tab.id : undefined}
                style={stretch ? { gridColumn: `span ${columns - lastRowCells + 1}` } : undefined}
                className={cn(
                  "group/cell h-full w-full min-h-0 min-w-0 flex-col",
                  show ? "flex" : "hidden",
                  grid && "overflow-hidden rounded-lg border bg-neutral-950 transition-colors duration-150",
                  grid && (active ? "border-accent/70" : "border-neutral-800 can-hover:hover:border-neutral-700")
                )}
              >
                {/* Header lives in the DOM in both modes (hidden in tab view) so the
                    tree stays structurally stable and terminals never remount. */}
                <div
                  className={cn(
                    "h-8 min-w-0 shrink-0 select-none items-center gap-2 pl-2.5 pr-1 coarse:h-11",
                    active ? "text-neutral-50" : "text-neutral-400 can-hover:group-hover/cell:text-neutral-200",
                    grid ? "flex" : "hidden"
                  )}
                  onDoubleClick={(event) => {
                    // Two quick clicks on one of its buttons are that button's.
                    if (!(event.target instanceof Element && event.target.closest("button"))) setViewMode("tabs");
                  }}
                >
                  <span className="shrink-0">{cellIcon(tab)}</span>
                  <span className="min-w-0 flex-1 truncate text-xs font-medium" title={cellTitle(tab)}>
                    {cellTitle(tab)}
                  </span>
                  <LimitedMarker session={tabSession(tab)} />
                  {tabSession(tab) ? (
                    <SessionStatusDot
                      sessionId={tab.id}
                      status={tabSession(tab)!.status}
                      backgroundLiveness={tabSession(tab)!.backgroundLiveness}
                      goal={tabSession(tab)!.goal}
                    />
                  ) : null}
                  <span className="flex shrink-0 items-center">
                    <IconButton
                      label="Open in tab view"
                      onClick={(event) => {
                        event.stopPropagation();
                        activateTab(tab.id);
                        setViewMode("tabs");
                      }}
                      className="h-6 w-6 can-hover:opacity-0 can-hover:focus-visible:opacity-100 can-hover:group-hover/cell:opacity-100"
                    >
                      <Maximize2 size={12} aria-hidden />
                    </IconButton>
                    <IconButton
                      label="Close tab"
                      onClick={(event) => {
                        event.stopPropagation();
                        void requestCloseTab(tab.id);
                      }}
                      className="h-6 w-6"
                    >
                      <X size={13} aria-hidden />
                    </IconButton>
                  </span>
                </div>
                <div className="min-h-0 flex-1">
                  {/* One boundary per tab: a tab whose view is still loading
                      never blanks the others. */}
                  <LazyBoundary>
                    {tab.type === "session" ? (
                      <TerminalView session={tab.session} active={active} viewMode={viewMode} />
                    ) : tab.type === "agent-chat" ? (
                      // `active={show}`, not `active={active}`: in grid view every
                      // visible cell keeps its thread stream open (§7.1 ties the
                      // stream to tab VISIBILITY), while a hidden tab drops it and
                      // repaints from the held snapshot when it comes back.
                      <AgentChatView
                        session={tab.session}
                        projectPath={ctx.kind === "project" ? ctx.project.path : ""}
                        active={show}
                      />
                    ) : tab.type === "git" ? (
                      // active={show}: in grid view every VISIBLE cell stays live, not
                      // only the focused one (TerminalView keeps focus-only semantics).
                      // Git/Files tabs only ever exist in project context, so the
                      // ternary just satisfies the type — ctx.project.path is defined.
                      <GitView projectPath={ctx.kind === "project" ? ctx.project.path : ""} active={show} />
                    ) : tab.type === "files" ? (
                      <FileBrowser
                        rootPath={ctx.kind === "project" ? ctx.project.path : ""}
                        active={show}
                        reveal={tab.reveal}
                      />
                    ) : tab.type === "browser" ? (
                      <BrowserView browser={tab.browser} active={active} />
                    ) : tab.type === "desktop" ? (
                      <DesktopView
                        desktop={tab.desktop}
                        active={active}
                        onLaunchApp={() =>
                          openLaunchDialog({ projectPath: tab.desktop.projectPath, targetDesktopId: tab.desktop.id })
                        }
                        onCloseTab={() => void requestCloseTab(tab.id)}
                      />
                    ) : tab.type === "whiteboard" ? (
                      <WhiteboardView path={tab.path} title={tab.title} active={show} />
                    ) : tab.type === "workflow" ? (
                      <WorkflowEditorTab
                        workflowId={tab.workflowId}
                        title={tab.title}
                        runId={tab.runId ?? null}
                        projectPath={ctx.kind === "project" ? ctx.project.path : ""}
                        active={active}
                        show={show}
                      />
                    ) : (
                      <TodoView todoId={tab.todoId} active={active} />
                    )}
                  </LazyBoundary>
                </div>
              </div>
            );
          })}
          {/* Divider overlays: absolutely-positioned siblings so they never alter
              the cell subtree (keys/order/nesting) — terminals must not remount.
              Grid-only; a single column/row yields no boundaries on that axis. */}
          {grid &&
            colBoundaries.map(({ i, frac }) => (
              <ResizeHandle
                key={`col-divider-${i}`}
                aria-label="Resize column"
                {...dividerProps("col", i)}
                style={{
                  position: "absolute",
                  top: 0,
                  // Not through the last row's stretched cell.
                  bottom:
                    lastRowCells < columns && i >= lastRowCells - 1
                      ? `calc((100% - ${(rowCount - 1) * GRID_GAP}px) * ${rowWeights[rowCount - 1] / rowTotal} + ${GRID_GAP}px)`
                      : 0,
                  left: `calc((100% - ${(columns - 1) * GRID_GAP}px) * ${frac} + ${i * GRID_GAP + GRID_GAP / 2}px)`
                }}
              />
            ))}
          {grid &&
            rowBoundaries.map(({ i, frac }) => (
              <ResizeHandle
                key={`row-divider-${i}`}
                aria-label="Resize row"
                {...dividerProps("row", i)}
                style={{
                  position: "absolute",
                  left: 0,
                  right: 0,
                  top: `calc((100% - ${(rowCount - 1) * GRID_GAP}px) * ${frac} + ${i * GRID_GAP + GRID_GAP / 2}px)`
                }}
              />
            ))}
        </div>
      </div>
    </div>
  );
};
