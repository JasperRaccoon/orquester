import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal, flushSync } from "react-dom";
import { useOpenLayer } from "../../hooks/use-open-layer";
import { cn } from "../../lib/cn";
import { usePortalContainer } from "../../lib/portal-container";
import {
  dropdownFocusTarget,
  dropdownHorizontalPosition,
  dropdownPanelMaxWidth,
  type DropdownRole
} from "./dropdown-logic";
import { Kbd } from "./kbd";
import { leave } from "./leave";

export interface DropdownProps {
  trigger: React.ReactNode;
  children: React.ReactNode;
  align?: "left" | "right";
  /** Tailwind width class for the panel. */
  width?: string;
  className?: string;
  /**
   * Also open on hover, for a panel that is a *readout* rather than a menu —
   * reading it is a glance, not a decision, and requiring a click costs one
   * interaction for information the pointer is already next to.
   *
   * Off by default, so every existing menu keeps click-only behaviour. Only a
   * **mouse** opens it (`pointerType === "mouse"`): on touch, `pointerenter`
   * fires on tap and would make the first tap open and the second close.
   * Click still works, and the panel stays open while the pointer is inside it
   * so its own controls remain reachable.
   * *T3: `apps/web/src/components/chat/ContextWindowMeter.tsx:39-42` —
   * `openOnHover delay={150} closeDelay={150}`.*
   */
  openOnHover?: boolean;
  /** Hover dwell before opening. T3's value; a shorter one opens on a pass-by. */
  hoverOpenDelay?: number;
  /** Grace after the pointer leaves, so the gap to the panel is crossable. */
  hoverCloseDelay?: number;
  /**
   * What the panel announces itself as: a `menu` (the default, unchanged), or
   * a `dialog` for a panel holding a readout and plain buttons rather than
   * menu items — the goal popover (goals §8.2). The trigger then says it opens
   * a dialog.
   */
  role?: DropdownRole;
  /** The panel's accessible name. */
  ariaLabel?: string;
  /**
   * Move focus into the panel when it opens — its first control, else the
   * panel itself — and give it back to the trigger when the panel closes from
   * the keyboard or from one of its own controls (an outside click leaves
   * focus where the click put it). Off by default: every existing menu keeps
   * its focus behaviour.
   */
  focusOnOpen?: boolean;
  /**
   * Extra classes for the trigger `<button>`: a focus ring, or `min-w-0
   * shrink` so a trigger in a crowded flex row may shrink below its content
   * (its own content then truncates) — the goal chip in a 360 px status line.
   */
  triggerClassName?: string;
  /**
   * Subscribe to the event that closes an open panel, e.g.
   * `dismissWhenChatTabLeaves(sessionId)`: a chat tab's popover must not
   * outlive its own tab being on screen, and must not close when that tab is
   * the one being activated. Called with the dismiss; returns its unsubscribe.
   * Focus is not moved back to the trigger — it lives in the tab just left.
   */
  dismissOn?: (dismiss: () => void) => () => void;
}

interface DropdownContextValue {
  close: () => void;
}

/** Shared so menu items work inside both the Dropdown and the mobile BottomSheet. */
export const DropdownContext = React.createContext<DropdownContextValue>({
  close: () => undefined
});

/** Fixed-viewport coordinates for the portaled panel. */
interface PanelPosition {
  top?: number;
  bottom?: number;
  left?: number;
  right?: number;
  maxHeight: number;
  maxWidth: number;
  /** Opened above its trigger (it then slides in from below). */
  up: boolean;
}

const GAP = 4;
const MARGIN = 8;

/**
 * Arrow keys, Home and End walk a menu's enabled items (the WAI-ARIA menu
 * pattern), wrapping at the ends. Shared with `ContextMenu`. A key typed into
 * a field inside the panel (a filter box) is left to the field.
 */
export function moveMenuFocus(event: React.KeyboardEvent<HTMLElement>): void {
  const { key } = event;
  if (key !== "ArrowDown" && key !== "ArrowUp" && key !== "Home" && key !== "End") return;
  const target = event.target as HTMLElement;
  if (target.closest("input, textarea, select, [contenteditable='true']")) return;
  const items = Array.from(
    event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitem"]:not([disabled]), [role="menuitemcheckbox"]:not([disabled]), [role="menuitemradio"]:not([disabled])')
  );
  if (items.length === 0) return;
  event.preventDefault();
  const at = items.indexOf(target);
  const next =
    key === "Home"
      ? 0
      : key === "End"
        ? items.length - 1
        : key === "ArrowDown"
          ? (at + 1) % items.length
          : (at <= 0 ? items.length : at) - 1;
  items[next].focus();
}

/**
 * Lightweight popover menu. The panel is rendered in a portal (`usePortalContainer`: `document.body` in the app)
 * with fixed positioning derived from the trigger, so it never gets clipped or
 * pushed around by `overflow`/flex ancestors (e.g. the scrollable tab strip).
 * Closes on outside click or Escape — an open layer while it is up
 * (`useOpenLayer`), hover-opened included, so the app-level key handlers that
 * run first leave that Escape to it. It flips vertically when there is no room
 * below, and a panel that would leave the viewport sideways is clamped back
 * inside (`dropdownHorizontalPosition`) — again whenever its size changes.
 */
export const Dropdown: React.FC<DropdownProps> = ({
  trigger,
  children,
  align = "left",
  width = "w-56",
  className,
  openOnHover = false,
  hoverOpenDelay = 150,
  hoverCloseDelay = 150,
  role,
  ariaLabel,
  focusOnOpen = false,
  triggerClassName,
  dismissOn
}) => {
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState<PanelPosition | null>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const panelRef = useRef<HTMLDivElement | null>(null);
  const panelObserver = useRef<ResizeObserver | null>(null);
  const hoverTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  /**
   * Close from the keyboard or from one of the panel's own controls. A panel
   * that took focus gives it back to its trigger — never stranded on a control
   * that has just disappeared. (An outside click closes without this: focus
   * goes where the click put it.)
   */
  const close = useCallback(() => {
    setOpen(false);
    if (focusOnOpen) triggerRef.current?.focus({ preventScroll: true });
  }, [focusOnOpen]);

  // Open, it is an open layer: Escape is this panel's to close, so the chat's
  // capture-phase listeners stand down (`lib/open-layers.ts`).
  useOpenLayer(open);
  const portalContainer = usePortalContainer();

  // Closed from outside (the caller's `dismissOn`): no focus move — the
  // trigger belongs to whatever just went off screen.
  const dismissQuietly = useCallback(() => setOpen(false), []);
  useEffect(
    () => open && dismissOn !== undefined ? dismissOn(dismissQuietly) : undefined,
    [open, dismissOn, dismissQuietly]
  );

  const cancelHoverTimer = useCallback(() => {
    if (hoverTimer.current !== null) {
      clearTimeout(hoverTimer.current);
      hoverTimer.current = null;
    }
  }, []);

  // A pending open/close must not outlive the component, or it fires against a
  // dead setState after the panel's owner unmounts (a chat tab closing).
  useEffect(() => cancelHoverTimer, [cancelHoverTimer]);

  const scheduleHover = useCallback(
    (next: boolean, delay: number) => {
      cancelHoverTimer();
      hoverTimer.current = setTimeout(() => {
        hoverTimer.current = null;
        setOpen(next);
      }, delay);
    },
    [cancelHoverTimer]
  );

  const hoverProps = openOnHover
    ? {
        onPointerEnter: (event: React.PointerEvent) => {
          if (event.pointerType !== "mouse") return;
          scheduleHover(true, hoverOpenDelay);
        },
        onPointerLeave: (event: React.PointerEvent) => {
          if (event.pointerType !== "mouse") return;
          scheduleHover(false, hoverCloseDelay);
        }
      }
    : {};

  const updatePosition = useCallback(() => {
    const el = triggerRef.current;
    if (!el) {
      return;
    }
    const rect = el.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom - MARGIN;
    const spaceAbove = rect.top - MARGIN;
    // Flip upward when there isn't room below (e.g. the sidebar-footer switcher).
    const openUp = spaceBelow < 280 && spaceAbove > spaceBelow;

    const vertical = openUp
      ? { bottom: window.innerHeight - rect.top + GAP }
      : { top: rect.bottom + GAP };
    // Anchored to the trigger; clamped inside the viewport once the panel has
    // been measured (the first pass has no panel yet — `attachPanel` measures
    // it before the browser paints).
    const horizontal = dropdownHorizontalPosition({
      align,
      triggerLeft: rect.left,
      triggerRight: rect.right,
      viewportWidth: window.innerWidth,
      panelWidth: panelRef.current?.getBoundingClientRect().width ?? null,
      margin: MARGIN
    });

    setPosition({
      ...vertical,
      ...horizontal,
      maxHeight: Math.max(120, (openUp ? spaceAbove : spaceBelow) - GAP),
      maxWidth: dropdownPanelMaxWidth(window.innerWidth, MARGIN),
      up: openUp
    });
  }, [align]);

  /**
   * The panel mounting: measure it and re-position before the browser paints
   * (a clamped panel never visibly jumps), and move focus into it when asked.
   * A new panel element mounts on every open, so this runs once per open.
   *
   * The horizontal position depends on the panel's width, so a panel that
   * changes width while open (the usage panel's tabs) is measured again: the
   * clamp of the old width would leave a narrower panel stranded mid-screen
   * and a wider one off the edge. `flushSync` because an observer callback
   * runs between layout and paint — a deferred update would paint the stale
   * position for a frame.
   */
  const attachPanel = useCallback(
    (node: HTMLDivElement | null) => {
      panelObserver.current?.disconnect();
      panelObserver.current = null;
      if (!node) leave(panelRef.current, 90, [[panelRef.current, { opacity: 0 }]]);
      panelRef.current = node;
      if (!node) return;
      updatePosition();
      if (typeof ResizeObserver !== "undefined") {
        panelObserver.current = new ResizeObserver(() => flushSync(updatePosition));
        panelObserver.current.observe(node);
      }
      if (focusOnOpen) dropdownFocusTarget(node).focus({ preventScroll: true });
    },
    [focusOnOpen, updatePosition]
  );

  // Position before paint to avoid a flash at the wrong spot.
  useLayoutEffect(() => {
    if (open) {
      updatePosition();
    }
  }, [open, updatePosition]);

  useEffect(() => {
    if (!open) {
      return;
    }

    // The event's path, not its target: a press inside a shadow root
    // targets its host as the document sees it.
    const onPointerDown = (event: MouseEvent) => {
      const path = event.composedPath();
      const trigger = triggerRef.current;
      const panel = panelRef.current;
      if (
        !(trigger !== null && path.includes(trigger)) &&
        !(panel !== null && path.includes(panel))
      ) {
        setOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        close();
      }
    };
    const onReflow = () => updatePosition();

    // Capture phase: a surface that stops the press from bubbling (the
    // workflow canvas's pan/zoom, a terminal) must still close the menu.
    document.addEventListener("mousedown", onPointerDown, true);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("resize", onReflow);
    // Reposition (capture phase) when any ancestor scrolls.
    window.addEventListener("scroll", onReflow, true);
    return () => {
      document.removeEventListener("mousedown", onPointerDown, true);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("resize", onReflow);
      window.removeEventListener("scroll", onReflow, true);
    };
  }, [close, open, updatePosition]);

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className={cn(
          "inline-flex app-no-drag rounded-md focus:outline-none focus-visible:ring-1 focus-visible:ring-accent",
          // A finger gets at least a 40px target; the trigger itself keeps its look.
          "coarse:min-h-10 coarse:min-w-10 coarse:items-center",
          triggerClassName
        )}
        onClick={() => {
          // A click is decisive: it must not be undone by a hover timer that
          // was already in flight when the pointer arrived.
          cancelHoverTimer();
          setOpen((value) => !value);
        }}
        aria-expanded={open}
        // A dialog says so before it opens; a menu keeps the markup it had.
        aria-haspopup={role === "dialog" ? "dialog" : undefined}
        // Marks the hover affordance in the DOM: it is the only observable
        // trace of `openOnHover` (handlers are not markup), so a render test
        // can assert the wiring, and a debugger can see why a panel opened
        // without a click.
        data-hover-open={openOnHover ? "true" : undefined}
        // The same, for a panel that takes focus when it opens.
        data-focus-on-open={focusOnOpen ? "true" : undefined}
        {...hoverProps}
      >
        {trigger}
      </button>
      {open &&
        position &&
        createPortal(
          <div
            ref={attachPanel}
            role={role ?? "menu"}
            aria-label={ariaLabel}
            tabIndex={focusOnOpen ? -1 : undefined}
            onKeyDown={role === "dialog" ? undefined : moveMenuFocus}
            {...hoverProps}
            style={{
              position: "fixed",
              top: position.top,
              bottom: position.bottom,
              left: position.left,
              right: position.right,
              maxHeight: position.maxHeight,
              maxWidth: position.maxWidth
            }}
            className={cn(
              // z-[120] so the panel sits above Modal (z-[100]) / BottomSheet
              // (z-[110]) when composed inside one — matches ContextMenu.
              "z-[120] overflow-y-auto overscroll-contain rounded-lg border border-neutral-800",
              "bg-neutral-900 p-1 shadow-xl app-no-drag",
              position.up ? "animate-menu-in-up" : "animate-menu-in",
              "motion-reduce:animate-none",
              focusOnOpen && "focus:outline-none",
              width,
              className
            )}
          >
            <DropdownContext.Provider value={{ close }}>{children}</DropdownContext.Provider>
          </div>,
          portalContainer
        )}
    </>
  );
};

export interface DropdownItemProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  icon?: React.ReactNode;
  /** Keep the menu open after activation (e.g. nested toggles). */
  keepOpen?: boolean;
  /** A destructive action: red, and still red under the pointer. */
  danger?: boolean;
  /** The shortcut that does the same thing, at the row's end. */
  shortcut?: string;
}

export const DropdownItem: React.FC<DropdownItemProps> = ({
  icon,
  keepOpen,
  danger,
  shortcut,
  className,
  children,
  onClick,
  ...props
}) => {
  const { close } = React.useContext(DropdownContext);
  return (
    <button
      type="button"
      role="menuitem"
      className={cn(
        // The corner nests in the panel's (10px, less its 4px of padding).
        "flex w-full min-w-0 items-center gap-2 rounded px-2 py-1.5 text-left text-ui text-neutral-300",
        // A finger gets a 40px row, and text to match.
        "coarse:gap-2.5 coarse:py-2.5 coarse:text-sm",
        "transition-colors hover:bg-neutral-800 hover:text-neutral-100 active:bg-neutral-700",
        "focus:outline-none focus-visible:bg-neutral-800 focus-visible:text-neutral-100",
        danger &&
          "text-danger hover:bg-danger-500/10 hover:text-danger active:bg-danger-500/20 focus-visible:bg-danger-500/10 focus-visible:text-danger",
        "disabled:pointer-events-none disabled:opacity-40",
        className
      )}
      onClick={(event) => {
        onClick?.(event);
        if (!keepOpen) {
          close();
        }
      }}
      {...props}
    >
      {icon && <span className="flex h-4 w-4 shrink-0 items-center justify-center opacity-70">{icon}</span>}
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {shortcut && <Kbd>{shortcut}</Kbd>}
    </button>
  );
};

export const DropdownLabel: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <div className="px-2 pb-1 pt-2 text-xs font-medium text-neutral-400">
    {children}
  </div>
);

export const DropdownSeparator: React.FC = () => (
  <div className="my-1 h-px bg-neutral-800" />
);

export const DropdownEmpty: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <div className="px-2 py-1.5 text-ui text-neutral-500">{children}</div>
);
