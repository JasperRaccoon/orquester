/**
 * The docked panel: between the tab content and the icon rail (desktop), a
 * resizable pane of its own on the shell's frame, with a header — the panel's
 * icon, its title and Close — over the active panel.
 *
 * **The contract with the panels** (`SavedPromptsPanel`, `PromptHistoryPanel`,
 * both taking `RightRailPanelProps`):
 * - The dock draws the chrome — the pane, the header (`px-3`), the resize
 *   handle (in the gap beside the pane) — and renders the panel into a body
 *   `div.flex.min-h-0.flex-1.flex-col.text-sm`. The panel's ROOT fills that
 *   body (`flex min-h-0 flex-1 flex-col`) and manages its own scrolling: a
 *   `min-h-0 flex-1 overflow-y-auto` region inside it, never a height of its
 *   own. Its padding is its own (every panel uses `px-3`, which lines up with
 *   the header). The dock clips horizontal overflow, and its width is the
 *   user's — content never sizes it.
 * - Props: `variant="docked"`, `projectPath` (the open project), `sessionId`
 *   (the visible chat tab, `useActiveChatTarget()`, or `null`), and no
 *   `onDelivered`. Only the active panel is mounted: switching panels
 *   unmounts the other, so state that must survive a switch lives in a store.
 * - Keys: handle them with React handlers inside the panel. An Escape the
 *   panel acts on must `preventDefault()` (or stop it), as `RailSearchInput`
 *   does when it clears itself; an Escape nothing handled leaves the dock,
 *   focus back in the visible chat's composer. Every other keydown that starts
 *   inside the dock stops at the dock: document-level listeners never see it
 *   (`dock-keyboard.ts`).
 */

import React from "react";
import { X } from "lucide-react";

import { activeChatTab } from "../../lib/agent-chat-active-tab";
import { KEYBOARD_SURFACE_PROPS } from "../../lib/keyboard-surfaces";
import { composerHandle, focusComposer } from "../agent-chat/composer/composer-bridge";
import { cn } from "../../lib/cn";
import { IconButton } from "../ui/icon-button";
import { ResizeHandle } from "../ui/resize-handle";
import { useActiveChatTarget } from "./chat-target";
import { dockKeyAction, useDockKeyboardLayer, useFocusInside } from "./dock-keyboard";
import { RIGHT_RAIL_DOCK_ID, RIGHT_RAIL_PANEL_REGISTRY } from "./panels";
import {
  clampRightRailWidth,
  resetRightRailWidth,
  rightRailCssBounds,
  rightRailState,
  rightRailWidthOf,
  setRightRailWidth
} from "./right-rail-state";
import type { DockPanelId, RightRailPanelProps } from "./types";

const TITLE_ID = `${RIGHT_RAIL_DOCK_ID}-title`;

/** The floating dock's narrowest (px) when the row allows it — a phone's width. */
const RIGHT_RAIL_MIN_FLOATING = 300;
/** What the floating dock leaves of the row (px): a strip of tab content to tap away on. */
const FLOATING_ROW_GAP = 48;

export interface RightRailDockProps {
  panel: DockPanelId;
  /** The open project's directory. */
  projectPath: string;
  /** The stored width (px); the render also caps it against the row. */
  width: number;
  /** The row the dock shares with the tab content and the rail: its width caps the dock's. */
  rowRef?: { readonly current: HTMLElement | null };
  /**
   * The row is too narrow to hold the dock beside the tab content: it floats
   * over the content's right edge instead, at its stored width (capped to the
   * row), with no resize handle — a drag there would store
   * a width sized for the squeezed row. An Escape that leaves it also closes it.
   */
  floating?: boolean;
  /** It was just opened from its button: it slides in. A dock already open when the app loads is simply there. */
  arrive?: boolean;
  /** It was just closed: drawn over the content, which already took its room back, while it slides away. */
  leaving?: boolean;
  /** Close the panel (its close button, and a floating dock's Escape). */
  onClose?: () => void;
}

/**
 * Hand the keyboard back after an Escape nothing in the dock handled: to the
 * visible chat's composer, caret at the end — else, with no chat on screen or
 * its composer not mounted, by blurring, which lets the dock's layer go.
 */
function leaveDock(dock: HTMLElement): void {
  const sessionId = activeChatTab();
  if (sessionId !== null && composerHandle(sessionId) !== null) {
    focusComposer(sessionId);
  }
  const focused = document.activeElement;
  if (focused instanceof HTMLElement && dock.contains(focused)) {
    focused.blur();
  }
}

/**
 * The dock's keydown handler, built over its layer's "is another layer open?"
 * question (`useDockKeyboardLayer`). The left sidebar's panels
 * (`sidebar/SidebarPanel.tsx`) hold the keyboard the same way.
 */
export function dockKeyDownHandler(
  otherLayerOpen: () => boolean
): (event: React.KeyboardEvent<HTMLElement>) => void {
  return (event) => {
    const dock = event.currentTarget;
    const target = event.target;
    const action = dockKeyAction({
      key: event.key,
      repeat: event.repeat,
      defaultPrevented: event.defaultPrevented,
      isComposing: event.nativeEvent.isComposing || event.keyCode === 229,
      targetInsideDock: target instanceof Node && dock.contains(target),
      otherLayerOpen
    });
    if (action === "ignore") return;
    event.stopPropagation();
    if (action === "leave") {
      event.preventDefault();
      leaveDock(dock);
    }
  };
}

/**
 * The panel itself, memoised on what it renders from: a width drag re-renders
 * the dock every frame, and the list inside must not follow it.
 */
const DockBody = React.memo(function DockBody({
  Component,
  projectPath
}: {
  Component: React.ComponentType<RightRailPanelProps>;
  projectPath: string;
}) {
  const sessionId = useActiveChatTarget();
  return (
    <div className="flex min-h-0 flex-1 animate-fade-in flex-col text-sm motion-reduce:animate-none">
      <Component sessionId={sessionId} projectPath={projectPath} variant="docked" />
    </div>
  );
});

export const RightRailDock: React.FC<RightRailDockProps> = ({
  panel,
  projectPath,
  width,
  rowRef,
  floating = false,
  arrive = false,
  leaving = false,
  onClose
}) => {
  const { title, Icon, Component } = RIGHT_RAIL_PANEL_REGISTRY[panel];
  // Opened, it eases in from the rail (one frame at rest first, so the
  // transition has a start). Only it moves: the tab content took its new
  // width in the frame the dock opened.
  const [entered, setEntered] = React.useState(!arrive);
  React.useEffect(() => {
    const frame = requestAnimationFrame(() => setEntered(true));
    return () => cancelAnimationFrame(frame);
  }, []);
  const [node, setNode] = React.useState<HTMLElement | null>(null);
  // An open layer while focus is inside: the chat's Escape arms and
  // Ctrl+Shift+A stand down while the user works in the panel.
  const focusInside = useFocusInside(node);
  const otherLayerOpen = useDockKeyboardLayer(focusInside);

  // The row's width, measured once per drag, at pointer-down — not on every
  // pointer move: it caps the drag so the tab content keeps its floor.
  const dragRowWidth = React.useRef<number | null>(null);
  // The width as drawn: on a narrowed window the CSS bounds below hold it
  // under the stored one, and a drag must start from what the user sees.
  const drawnWidth = (): number => node?.getBoundingClientRect().width || rightRailWidthOf(rightRailState(), panel);
  // Each panel's own range (the Device panel's is wider).
  const bounds = rightRailCssBounds(panel);
  const startDrag = (): number => {
    dragRowWidth.current = rowRef?.current?.getBoundingClientRect().width ?? null;
    return -drawnWidth();
  };

  // Opened floating from its rail button, the panel takes the keyboard (the
  // button's focus would leave Escape with nothing to close). Only from the
  // button or from nowhere: a window narrowed while the user types in the
  // composer must not pull focus out of it.
  React.useEffect(() => {
    if (!floating || leaving || node === null) return;
    const active = node.ownerDocument.activeElement;
    const fromRail = active instanceof HTMLElement && active.getAttribute("aria-controls") === RIGHT_RAIL_DOCK_ID;
    if (active === null || active === node.ownerDocument.body || fromRail) node.focus({ preventScroll: true });
  }, [floating, leaving, node, panel]);

  const keyDown = dockKeyDownHandler(otherLayerOpen);
  const onKeyDown = (event: React.KeyboardEvent<HTMLElement>): void => {
    const handledBefore = event.defaultPrevented;
    keyDown(event);
    // Floating over the tab content, leaving the panel puts it away: the
    // composer it hands the keyboard to may sit under it.
    if (floating && event.key === "Escape" && !handledBefore && event.defaultPrevented) onClose?.();
  };

  // The Close button goes with the panel: the keyboard moves to the rail
  // button that opens it again, never to <body>.
  const close = (): void => {
    document.querySelector<HTMLElement>(`[aria-controls="${RIGHT_RAIL_DOCK_ID}"]`)?.focus({ preventScroll: true });
    onClose?.();
  };

  return (
    <aside
      ref={setNode}
      id={RIGHT_RAIL_DOCK_ID}
      aria-labelledby={TITLE_ID}
      // Focusable itself, so a click anywhere in the panel keeps the
      // keyboard in the dock rather than dropping it on <body> (where a
      // bare Escape interrupts the running turn). Focus pulled back to it
      // after its element went away shows, for a keyboard user, as a ring.
      tabIndex={-1}
      onKeyDown={onKeyDown}
      // The chat's chords stand down for keys typed in here (`lib/keyboard-surfaces.ts`).
      {...KEYBOARD_SURFACE_PROPS}
      data-floating={floating ? "" : undefined}
      {...(leaving ? { inert: "", "aria-hidden": true } : {})}
      className={cn(
        "group/dock min-h-0 shrink-0 outline-none",
        // Over the content: a floating dock, and any dock on its way out. The
        // rail (44px) and the gap beside it stay clear.
        floating || leaving
          ? "absolute bottom-0 right-[3.125rem] top-0 z-30 md:bottom-1.5 short:!bottom-0"
          : "relative",
        "transition-[transform,opacity] motion-reduce:transition-none",
        leaving ? "pointer-events-none duration-150 ease-in" : "duration-[220ms] ease-out-expo",
        entered && !leaving ? "translate-x-0 opacity-100" : "translate-x-6 opacity-0"
      )}
      style={
        floating
          ? {
              width,
              // Over the content, it keeps a strip of the content in view
              // (the scrim there closes it), and never spills past the row.
              minWidth: `min(${RIGHT_RAIL_MIN_FLOATING}px, 100% - ${FLOATING_ROW_GAP}px)`,
              maxWidth: `calc(100% - ${FLOATING_ROW_GAP}px)`
            }
          : {
              width,
              // The render-time guard behind the drag clamp, against the live
              // row: a window narrowed after the drag still leaves the tab
              // content its floor, which wins over the dock's minimum — the dock
              // gives way (down to nothing) and the rail stays whole.
              minWidth: bounds.minWidth,
              maxWidth: bounds.maxWidth
            }
      }
    >
      {/* The handle grows its value to the RIGHT (`base + (x − start)`); the
          dock sits on the right and grows to the LEFT, so the handle drives
          the NEGATED width — dragging left widens it. Live frames update the
          state only; the release persists (the sidebar's pattern). It lies in
          the 6px gap beside the pane and its grip (the `separator`) runs a
          few pixels into the dock, never the other way: over the content it
          would cover the chat's — or a terminal's — scrollbar. */}
      {floating || leaving ? null : (
        <ResizeHandle
          orientation="vertical"
          aria-label="Resize side panel"
          className={cn(
            "absolute inset-y-0 -left-1.5 z-10 w-1.5",
            "[&>[role=separator]]:left-0 [&>[role=separator]]:w-2.5 [&>[role=separator]]:translate-x-0 coarse:[&>[role=separator]]:w-4",
            // The seam is a short grip in the middle of the gap, not a full-height line.
            "[&>span]:inset-y-auto [&>span]:left-1/2 [&>span]:top-1/2 [&>span]:h-12 [&>span]:w-[3px] [&>span]:-translate-x-1/2 [&>span]:-translate-y-1/2 [&>span]:rounded-full"
          )}
          getCurrent={startDrag}
          clamp={(next) => -clampRightRailWidth(-next, dragRowWidth.current, panel)}
          onResize={(next) => setRightRailWidth(-next, { persist: false, rowWidth: dragRowWidth.current, panel })}
          onCommit={(next) => setRightRailWidth(-next, { persist: true, rowWidth: dragRowWidth.current, panel })}
          onReset={() => resetRightRailWidth(panel)}
        />
      )}
      <div
        className={cn(
          "flex h-full min-h-0 w-full flex-col overflow-hidden rounded-xl border border-neutral-800 bg-neutral-950",
          "group-focus-visible/dock:ring-1 group-focus-visible/dock:ring-inset group-focus-visible/dock:ring-accent",
          floating && "shadow-2xl"
        )}
      >
        <header className="flex h-12 shrink-0 items-center gap-2 pl-3 pr-2 short:h-10">
          <Icon size={16} aria-hidden className="shrink-0 text-neutral-400" />
          <h2 id={TITLE_ID} title={title} className="min-w-0 flex-1 truncate text-read font-medium text-neutral-50">
            {title}
          </h2>
          {onClose ? (
            <IconButton label={`Close ${title}`} onClick={close}>
              <X size={16} aria-hidden />
            </IconButton>
          ) : null}
        </header>
        <DockBody key={panel} Component={Component} projectPath={projectPath} />
      </div>
    </aside>
  );
};
