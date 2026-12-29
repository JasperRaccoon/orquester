import React from "react";
import { ChartNoAxesColumn, TabletSmartphone, Waypoints, type LucideIcon } from "lucide-react";
import { KNOWLEDGE_GRAPH_PLUGIN_ID } from "@orquester/api";
import { cn } from "../../lib/cn";
import { useDevicesEnabled } from "../../lib/devices/hooks";
import { isComposingKey } from "../../lib/ime";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { ActivityBar } from "./ActivityBar";
import { ProjectsView } from "./ProjectsView";
import { SidebarPanel } from "./SidebarPanel";
import {
  SIDEBAR_OVERLAY_QUERY,
  setSidebarOverlayOpen,
  useSidebarCollapsed,
  useSidebarOverlayOpen,
  useSidebarView
} from "./sidebar-view";
import { ServerSwitcher } from "../servers";
import { ResizeHandle } from "../ui";
import { useIsDesktop, useMediaQuery } from "../../hooks";
import { useBackClose } from "../../hooks/use-back-close";
import { openTrackedLayer } from "../../lib/open-layers";
import { serverViewOpen, useAppStore, useSidebarWidth } from "../../store/app";
import { SIDEBAR_MIN, SIDEBAR_MAX, PANE_FLEX_RESERVE } from "../../lib/panel-sizes";

/** One of the drawer's ways to a server-level view; opening it closes the drawer. */
const DrawerEntry: React.FC<{ label: string; Icon: LucideIcon; open: boolean; onOpen: () => void }> = ({
  label,
  Icon,
  open,
  onOpen
}) => (
  <button
    type="button"
    aria-pressed={open}
    onClick={onOpen}
    className={cn(
      "flex h-12 min-w-0 flex-1 flex-col items-center justify-center gap-0.5 rounded-md text-micro font-medium transition-colors duration-150",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
      open ? "bg-accent-solid/15 text-accent" : "text-neutral-400 can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-100 active:bg-neutral-800/70"
    )}
  >
    <Icon size={17} strokeWidth={1.75} aria-hidden className="shrink-0" />
    <span className="max-w-full truncate">{label}</span>
  </button>
);

/** Knowledge, while the Knowledge Graph plugin is on. */
export const KnowledgeDrawerEntry: React.FC = () => {
  const on = useAppStore((s) => isGlobalPluginEnabled(s.plugins, KNOWLEDGE_GRAPH_PLUGIN_ID));
  const open = useAppStore((s) => s.knowledgeView.open);
  const openKnowledge = useAppStore((s) => s.openKnowledge);
  return on ? <DrawerEntry label="Knowledge" Icon={Waypoints} open={open} onOpen={openKnowledge} /> : null;
};

/** The drawer's row of server-level views: a phone has no activity bar. */
const DrawerViews: React.FC = () => {
  const devicesOn = useDevicesEnabled();
  const devicesOpen = useAppStore((s) => s.devicesFleetOpen);
  const usageOpen = useAppStore((s) => s.usageViewOpen);
  return (
    <div className="flex shrink-0 gap-1 border-t border-neutral-800 px-2 pt-1.5">
      <KnowledgeDrawerEntry />
      {devicesOn && (
        <DrawerEntry label="Devices" Icon={TabletSmartphone} open={devicesOpen} onOpen={() => useAppStore.getState().openDevicesFleet()} />
      )}
      <DrawerEntry label="Usage" Icon={ChartNoAxesColumn} open={usageOpen} onOpen={() => useAppStore.getState().openUsageView()} />
    </div>
  );
};

/**
 * A finger swipe towards the left edge over the phone drawer closes it, as the
 * platform's own drawers do; a short or mostly vertical move (a scroll) is not
 * a swipe. Touch events, not pointer events: the drawer's list is a native
 * scroller, and the browser cancels a pointer as soon as it starts panning,
 * while touch events run to their end.
 */
function useSwipeToClose(onClose: () => void) {
  const start = React.useRef<{ x: number; y: number } | null>(null);
  return {
    onTouchStart: (event: React.TouchEvent) => {
      const touch = event.touches[0];
      start.current = event.touches.length === 1 && touch ? { x: touch.clientX, y: touch.clientY } : null;
    },
    onTouchEnd: (event: React.TouchEvent) => {
      const from = start.current;
      start.current = null;
      const touch = event.changedTouches[0];
      if (!from || !touch) return;
      const dx = touch.clientX - from.x;
      const dy = touch.clientY - from.y;
      if (dx < -60 && Math.abs(dx) > Math.abs(dy) * 1.5) onClose();
    },
    onTouchCancel: () => {
      start.current = null;
    }
  };
}

/**
 * Left navigation. Desktop: the activity bar, then the resizable panel it
 * picks — the projects tree (opened agents, workspaces), workflows or Agent Profiles —
 * over the server footer. Clicking the showing view's activity button hides
 * the panel (and brings it back). Where a docked panel would eat half the
 * screen — a touch screen under `lg`, a phone in landscape — the panel starts
 * hidden and slides over the main area instead, closing once a project or
 * tab is picked (`SIDEBAR_OVERLAY_QUERY`).
 * Mobile: an off-canvas drawer (with backdrop) toggled from the top bar,
 * holding the projects tree, then Knowledge, Devices and Usage (the activity
 * bar's non-view buttons); a phone reaches workflows from its bottom section
 * bar. Back, a tap on the backdrop or a swipe left closes the drawer.
 */
export const Sidebar: React.FC = () => {
  const isDesktop = useIsDesktop();
  const overlay = useMediaQuery(SIDEBAR_OVERLAY_QUERY);
  const view = useSidebarView();
  const collapsed = useSidebarCollapsed();
  const overlayOpen = useSidebarOverlayOpen();
  const drawerOpen = useAppStore((s) => s.sidebarDrawerOpen);
  const setDrawer = useAppStore((s) => s.setSidebarDrawer);
  const sidebarWidth = useSidebarWidth();
  const setSidebarWidth = useAppStore((s) => s.setSidebarWidth);
  const resetSidebarWidth = useAppStore((s) => s.resetSidebarWidth);
  const closeDrawer = React.useCallback(() => setDrawer(false), [setDrawer]);
  const swipe = useSwipeToClose(closeDrawer);
  useBackClose(!isDesktop && drawerOpen, closeDrawer);

  // Overlay mode: the panel steps aside once the user has picked where to go
  // (another project, another tab, a server-level view), like the phone drawer.
  const overlayShowing = isDesktop && overlay && overlayOpen;
  const closeOverlay = React.useCallback(() => setSidebarOverlayOpen(false), []);
  // Open, the overlay is a layer of its own: its Escape closes it (and the
  // chat behind it leaves that key alone) — but only while it is the newest
  // layer, so the Escape that closes a menu or dialog opened from the panel
  // leaves the panel up. Which layer is newest is read in the capture phase,
  // before a closing menu lets go of its own.
  React.useEffect(() => {
    if (!overlayShowing) return undefined;
    const layer = openTrackedLayer();
    let newestAtPress = false;
    const onCapture = (event: KeyboardEvent) => {
      if (event.key === "Escape") newestAtPress = !isComposingKey(event) && layer.isTopmost();
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && newestAtPress && !event.defaultPrevented) closeOverlay();
    };
    document.addEventListener("keydown", onCapture, true);
    document.addEventListener("keydown", onKey);
    return () => {
      layer.release();
      document.removeEventListener("keydown", onCapture, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [overlayShowing, closeOverlay]);
  // A closing overlay turns inert: focus inside it would drop to <body> (where
  // a bare Escape reaches the chat), so it moves to the view's activity button.
  const overlayRef = React.useRef<HTMLElement | null>(null);
  React.useLayoutEffect(() => {
    if (overlayShowing) return;
    const panel = overlayRef.current;
    if (!panel || !panel.contains(document.activeElement)) return;
    document.querySelector<HTMLElement>(`[data-sidebar-view="${view}"]`)?.focus();
  }, [overlayShowing, view]);
  const target = useAppStore((s) => {
    const path = s.currentProject?.path ?? "";
    return `${path}\u0000${s.activeTabByProject[path] ?? ""}\u0000${serverViewOpen(s) ? 1 : 0}`;
  });
  const lastTarget = React.useRef(target);
  React.useEffect(() => {
    if (lastTarget.current === target) return;
    lastTarget.current = target;
    if (overlayShowing) closeOverlay();
  }, [target, overlayShowing, closeOverlay]);
  // Leaving overlay mode (a rotation, a wider window) drops a stale overlay flag.
  React.useEffect(() => {
    if (!overlay) closeOverlay();
  }, [overlay, closeOverlay]);

  // --- Desktop ---
  if (isDesktop) {
    const panel = (
      <>
        {view === "projects" ? <ProjectsView /> : <SidebarPanel key={view} id={view} />}
        <ServerSwitcher />
      </>
    );
    if (overlay) {
      // Over the main area, right of the activity bar; never wider than the
      // screen minus a strip of the content behind it (a tap there closes).
      return (
        <>
          <ActivityBar overlay />
          <div
            aria-hidden
            onClick={closeOverlay}
            className={cn(
              "fixed inset-y-0 left-[calc(3.5rem+env(safe-area-inset-left))] right-0 z-40 bg-black/40 transition-opacity duration-200 motion-reduce:transition-none",
              overlayShowing ? "opacity-100" : "pointer-events-none opacity-0"
            )}
          />
          <aside
            ref={overlayRef}
            aria-label="Sidebar"
            {...(overlayShowing ? {} : { inert: "", "aria-hidden": true })}
            className={cn(
              "fixed inset-y-0 left-[calc(3.5rem+env(safe-area-inset-left))] z-50 flex flex-col rounded-r-xl bg-neutral-900 shadow-2xl",
              "pb-[env(safe-area-inset-bottom)] pt-[env(safe-area-inset-top)]",
              "transition-[transform,visibility] duration-[250ms] ease-out-expo motion-reduce:transition-none",
              overlayShowing ? "visible translate-x-0" : "invisible -translate-x-[calc(100%+3.5rem)]"
            )}
            // At least 20rem: the overlay has no resize handle, and a touch
            // screen's controls need the room a narrow stored width denies.
            style={{ width: `max(${sidebarWidth}px, 20rem)`, maxWidth: "calc(100vw - 3.5rem - env(safe-area-inset-left) - 3rem)" }}
          >
            {panel}
          </aside>
        </>
      );
    }
    // No line of its own: the pane beside it has the edge. The ResizeHandle is a
    // zero-footprint overlay seam that paints only on hover/drag. The
    // `maxWidth` guard keeps the main area from collapsing on a narrow window.
    return (
      <>
        <ActivityBar overlay={false} />
        {!collapsed && (
          <>
            <aside
              aria-label="Sidebar"
              className="flex shrink-0 flex-col"
              style={{ width: sidebarWidth, maxWidth: `calc(100% - ${PANE_FLEX_RESERVE}px)` }}
            >
              {panel}
            </aside>
            <ResizeHandle
              orientation="vertical"
              aria-label="Resize sidebar"
              getCurrent={() => useAppStore.getState().sidebarWidth}
              min={SIDEBAR_MIN}
              max={SIDEBAR_MAX}
              onResize={(px) => setSidebarWidth(px, false)}
              onCommit={(px) => setSidebarWidth(px, true)}
              onReset={resetSidebarWidth}
            />
          </>
        )}
      </>
    );
  }

  // --- Mobile drawer ---
  // The backdrop fades with the drawer; a closed drawer stays mounted off
  // canvas (its agents' "seen" state depends on it) but is inert, so neither
  // Tab nor a screen reader wanders into it.
  return (
    <>
      <div
        aria-hidden
        onClick={closeDrawer}
        className={cn(
          "fixed inset-0 z-40 bg-black/50 transition-opacity duration-200 motion-reduce:transition-none",
          drawerOpen ? "opacity-100" : "pointer-events-none opacity-0"
        )}
      />
      <aside
        aria-label="Sidebar"
        {...(drawerOpen ? {} : { inert: "", "aria-hidden": true })}
        {...swipe}
        className={cn(
          "fixed inset-y-0 left-0 z-50 flex w-80 max-w-[85vw] flex-col rounded-r-xl bg-neutral-900 shadow-2xl",
          "pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] pt-[env(safe-area-inset-top)]",
          "transition-[transform,visibility] duration-[250ms] ease-out-expo motion-reduce:transition-none",
          drawerOpen ? "visible translate-x-0" : "invisible -translate-x-full"
        )}
      >
        <ProjectsView />
        <DrawerViews />
        <ServerSwitcher />
      </aside>
    </>
  );
};
