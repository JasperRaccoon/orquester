/**
 * Which panel the desktop sidebar shows, picked on its activity bar: the
 * projects tree, the workflows panel or Agent Profiles. A per-device viewing
 * preference, so it lives in localStorage under `orquester:sidebar-view` as
 * the bare id, validated on load: anything else (a payload from another
 * bundle, a storage error) is the projects tree. "profile" once named the
 * per-agent config editor (now Settings → Agent config); a stored "profile"
 * opens Agent Profiles, its successor in the slot.
 */

import React from "react";

export type SidebarView = "projects" | "workflows" | "profile";

const STORAGE_KEY = "orquester:sidebar-view";

export function parseSidebarView(raw: unknown): SidebarView {
  return raw === "workflows" || raw === "profile" ? raw : "projects";
}

function loadSidebarView(): SidebarView {
  try {
    return typeof localStorage === "undefined" ? "projects" : parseSidebarView(localStorage.getItem(STORAGE_KEY));
  } catch {
    return "projects";
  }
}

function saveSidebarView(view: SidebarView): void {
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(STORAGE_KEY, view);
  } catch {
    /* ignore quota/availability errors — the choice stays in memory only */
  }
}

let current: SidebarView | null = null;
const listeners = new Set<() => void>();

function sidebarView(): SidebarView {
  if (current === null) current = loadSidebarView();
  return current;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function setSidebarView(view: SidebarView): void {
  if (sidebarView() === view) return;
  current = view;
  saveSidebarView(view);
  for (const listener of [...listeners]) listener();
}

export function useSidebarView(): SidebarView {
  return React.useSyncExternalStore(subscribe, sidebarView, sidebarView);
}

/* ── Panel visibility ───────────────────────────────────────────────────── */

/**
 * Whether the desktop sidebar's panel (the column the activity bar picks)
 * shows. Clicking the active view's activity button hides it and clicking it
 * again brings it back, as in an editor's activity bar.
 *
 * Two modes, picked by the viewport:
 * - **docked** (a wide, mouse-driven window): the panel sits beside the main
 *   area and the choice is remembered per device (`orquester:sidebar-collapsed`).
 * - **overlay** ({@link SIDEBAR_OVERLAY_QUERY}: a touch screen under `lg`, or a
 *   viewport under 500px tall — a tablet in portrait, a phone in landscape):
 *   the panel would eat half the screen, so it starts hidden and slides over
 *   the main area when asked for, closing again once something is picked.
 *   That state lives in memory only.
 */
export const SIDEBAR_OVERLAY_QUERY = "((pointer: coarse) and (max-width: 1023px)), (max-height: 500px)";

const COLLAPSED_KEY = "orquester:sidebar-collapsed";

/** A stored collapse flag: only the exact "1" collapses; anything else is the open default. */
function parseSidebarCollapsed(raw: unknown): boolean {
  return raw === "1";
}

export interface SidebarPanelState {
  view: SidebarView;
  /** Docked mode: the panel is hidden. */
  collapsed: boolean;
  /** Overlay mode: the panel is showing over the main area. */
  overlayOpen: boolean;
}

/**
 * What a click on an activity-bar view button does: another view opens that
 * view (showing the panel); the view already showing hides the panel, and a
 * hidden panel's own view shows it again.
 */
export function activityClick(state: SidebarPanelState, clicked: SidebarView, overlay: boolean): SidebarPanelState {
  if (overlay) {
    const showing = state.overlayOpen && state.view === clicked;
    return { ...state, view: clicked, overlayOpen: !showing };
  }
  const showing = !state.collapsed && state.view === clicked;
  return { ...state, view: clicked, collapsed: showing };
}

let collapsed: boolean | null = null;
let overlayOpen = false;
const panelListeners = new Set<() => void>();

function loadCollapsed(): boolean {
  try {
    return typeof localStorage === "undefined" ? false : parseSidebarCollapsed(localStorage.getItem(COLLAPSED_KEY));
  } catch {
    return false;
  }
}

function sidebarCollapsed(): boolean {
  if (collapsed === null) collapsed = loadCollapsed();
  return collapsed;
}

function sidebarOverlayOpen(): boolean {
  return overlayOpen;
}

function subscribePanel(listener: () => void): () => void {
  panelListeners.add(listener);
  return () => {
    panelListeners.delete(listener);
  };
}

function notifyPanel(): void {
  for (const listener of [...panelListeners]) listener();
}

export function setSidebarCollapsed(next: boolean): void {
  if (sidebarCollapsed() === next) return;
  collapsed = next;
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(COLLAPSED_KEY, next ? "1" : "0");
  } catch {
    /* in memory only */
  }
  notifyPanel();
}

export function setSidebarOverlayOpen(next: boolean): void {
  if (overlayOpen === next) return;
  overlayOpen = next;
  notifyPanel();
}

export function useSidebarCollapsed(): boolean {
  return React.useSyncExternalStore(subscribePanel, sidebarCollapsed, sidebarCollapsed);
}

export function useSidebarOverlayOpen(): boolean {
  return React.useSyncExternalStore(subscribePanel, sidebarOverlayOpen, sidebarOverlayOpen);
}

/** The activity bar's view buttons: {@link activityClick} applied to the live state. */
export function clickSidebarView(clicked: SidebarView, overlay: boolean): void {
  const next = activityClick(
    { view: sidebarView(), collapsed: sidebarCollapsed(), overlayOpen },
    clicked,
    overlay
  );
  setSidebarView(next.view);
  if (overlay) setSidebarOverlayOpen(next.overlayOpen);
  else setSidebarCollapsed(next.collapsed);
}

/**
 * Shows the projects panel in whichever mode the viewport is in — the way in
 * from a "select a project" prompt when the panel is hidden.
 */
export function showProjectsPanel(): void {
  setSidebarView("projects");
  const overlay =
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia(SIDEBAR_OVERLAY_QUERY).matches;
  if (overlay) setSidebarOverlayOpen(true);
  else setSidebarCollapsed(false);
}
