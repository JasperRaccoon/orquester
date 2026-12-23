import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackClose } from "../../hooks/use-back-close";
import { useIsDesktop, useMediaQuery } from "../../hooks/use-media-query";
import { useOpenLayer } from "../../hooks/use-open-layer";
import { cn } from "../../lib/cn";
import { usePortalContainer } from "../../lib/portal-container";
import { moveMenuFocus } from "./dropdown";
import { leave } from "./leave";
import { BottomSheet } from "./sheet";

export interface ContextMenuItem {
  label: string;
  icon?: React.ReactNode;
  onClick: () => void;
  disabled?: boolean;
  danger?: boolean;
  /**
   * A second, muted line under the label, wrapped in full — e.g. why a
   * disabled item is refused. Shown as text because a disabled item takes no
   * pointer events, so a tooltip would never appear on it.
   */
  description?: string;
}

export interface ContextMenuProps {
  x: number;
  y: number;
  items: ContextMenuItem[];
  onClose: () => void;
  /** What the menu is about (a file's name): the phone sheet's heading and the menu's accessible name. */
  title?: string;
}

const WIDTH = 192;
/** A menu with descriptions grows up to this wide (within the viewport) before they wrap. */
const DESCRIBED_MAX_WIDTH = "min(18rem, calc(100vw - 16px))";
/** Space kept between the menu and the viewport's right / bottom edge. */
const EDGE_X = 8;
const EDGE_Y = 6;

/**
 * A context menu: cursor-anchored where there is a mouse-sized screen, a
 * bottom sheet on a phone (thumb-sized rows, reachable from the bottom of the
 * screen, wrapping descriptions in full). Both close on Escape and Back.
 *
 * "A phone" asks both queries, so a test DOM that answers every query alike
 * (or has none) keeps the anchored menu.
 */
export const ContextMenu: React.FC<ContextMenuProps> = (props) => {
  const narrow = useMediaQuery("(max-width: 767.98px)");
  const desktop = useIsDesktop();
  return narrow && !desktop ? <ContextMenuSheet {...props} /> : <ContextMenuPopover {...props} />;
};

/** The phone's context menu: the same items as rows of a bottom sheet. */
const ContextMenuSheet: React.FC<ContextMenuProps> = ({ items, onClose, title }) => (
  <BottomSheet open onClose={onClose} label={title ?? "Actions"}>
    {/* The thing the menu is about (a file or project name), cut
        to one line. */}
    {title && (
      <p className="truncate px-2 pb-2 text-read font-medium text-neutral-100" title={title}>
        {title}
      </p>
    )}
    <div role="menu" aria-label={title ?? "Actions"} onKeyDown={moveMenuFocus}>
      {items.map((item) => (
        <button
          key={item.label}
          type="button"
          role="menuitem"
          disabled={item.disabled}
          onClick={() => {
            item.onClick();
            onClose();
          }}
          className={cn(
            "flex min-h-11 w-full gap-3 rounded-lg px-2 py-2.5 text-left transition-colors",
            "focus:outline-none focus-visible:bg-neutral-800",
            item.description ? "items-start" : "items-center disabled:opacity-40",
            "disabled:pointer-events-none",
            item.danger ? "text-danger active:bg-danger-500/10" : "text-neutral-200 active:bg-neutral-800"
          )}
        >
          {item.icon && (
            <span
              className={cn(
                "flex h-5 w-5 shrink-0 items-center justify-center opacity-70",
                item.description && "mt-0.5",
                item.description && item.disabled && "opacity-40"
              )}
            >
              {item.icon}
            </span>
          )}
          <span className="min-w-0 flex-1">
            <span className={cn("block truncate", item.description && item.disabled && "opacity-40")}>{item.label}</span>
            {item.description && (
              <span className="mt-0.5 block whitespace-normal break-words text-xs leading-snug text-neutral-400">
                {item.description}
              </span>
            )}
          </span>
        </button>
      ))}
    </div>
  </BottomSheet>
);

/**
 * Cursor-anchored menu rendered in a portal; closes on outside click/Escape/scroll.
 * Mounted only while open, so it is an open layer for its whole life
 * (`useOpenLayer`): its Escape is its own, and on a phone so is Back
 * (`useBackClose`) — a long-pressed row's menu closes before anything under it.
 * Focus moves into it (arrow keys walk the items) and goes back where it was
 * when it closes.
 */
const ContextMenuPopover: React.FC<ContextMenuProps> = ({ x, y, items, onClose, title }) => {
  useOpenLayer(true);
  useBackClose(true, onClose);
  const portalContainer = usePortalContainer();
  useEffect(() => {
    const close = () => onClose();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    document.addEventListener("mousedown", close);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("mousedown", close);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [onClose]);

  // Measured before paint, so a menu near an edge (wrapped descriptions included) opens inside the viewport.
  const ref = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState({ left: x, top: y });
  useLayoutEffect(() => {
    const menu = ref.current;
    if (!menu) return;
    // A menu sized by its content is measured at the left edge, where nothing narrows it.
    const shown = menu.style.left;
    menu.style.left = "0px";
    const box = menu.getBoundingClientRect();
    menu.style.left = shown;
    // Inside the viewport on every side; a menu taller than the room scrolls (max-height below).
    const left = Math.max(EDGE_X, Math.min(x, window.innerWidth - box.width - EDGE_X));
    const top = Math.max(EDGE_Y, Math.min(y, window.innerHeight - box.height - EDGE_Y));
    setPlace((current) => (current.left === left && current.top === top ? current : { left, top }));
  }, [x, y, items]);

  // Keyboard focus goes into the menu, and back to where it was when the menu
  // closes — unless the close moved it on purpose (a click elsewhere, an item
  // that opened a field).
  useLayoutEffect(() => {
    const menu = ref.current;
    if (!menu) return undefined;
    const root = menu.getRootNode() as Document | ShadowRoot;
    const active = root.activeElement;
    const before = active instanceof HTMLElement && active !== document.body ? active : null;
    menu.focus({ preventScroll: true });
    return () => {
      const now = root.activeElement;
      const stranded = now === null || now === document.body || menu.contains(now);
      if (stranded && before?.isConnected) before.focus({ preventScroll: true });
      leave(menu, 90, [[menu, { opacity: 0 }]]);
    };
  }, []);

  const described = items.some((item) => item.description);

  return createPortal(
    <div
      ref={ref}
      role="menu"
      aria-label={title}
      tabIndex={-1}
      onKeyDown={moveMenuFocus}
      style={{
        position: "fixed",
        top: place.top,
        left: place.left,
        maxHeight: `calc(100dvh - ${EDGE_Y * 2}px)`,
        ...(described ? { minWidth: WIDTH, maxWidth: DESCRIBED_MAX_WIDTH } : { width: WIDTH, maxWidth: `calc(100vw - ${EDGE_X * 2}px)` })
      }}
      onMouseDown={(e) => e.stopPropagation()}
      className={cn(
        "z-[120] overflow-y-auto overscroll-contain rounded-lg border border-neutral-800 bg-neutral-900 p-1",
        "shadow-xl outline-none animate-menu-in motion-reduce:animate-none"
      )}
    >
      {items.map((item) => (
        <button
          key={item.label}
          type="button"
          role="menuitem"
          disabled={item.disabled}
          onClick={() => {
            item.onClick();
            onClose();
          }}
          className={cn(
            "flex w-full gap-2 rounded px-2 py-1.5 text-left text-ui transition-colors coarse:py-2.5 coarse:text-sm",
            "focus:outline-none",
            // A described item dims only its icon and label: its reason stays readable.
            item.description ? "items-start" : "items-center disabled:opacity-40",
            "disabled:pointer-events-none",
            item.danger
              ? "text-danger hover:bg-danger-500/10 focus-visible:bg-danger-500/10"
              : "text-neutral-300 hover:bg-neutral-800 hover:text-neutral-100 focus-visible:bg-neutral-800 focus-visible:text-neutral-100"
          )}
        >
          {item.icon && (
            <span
              className={cn(
                "flex h-4 w-4 shrink-0 items-center justify-center opacity-70",
                // Level with the label's line, not the middle of a wrapped reason.
                item.description && "mt-0.5",
                item.description && item.disabled && "opacity-40"
              )}
            >
              {item.icon}
            </span>
          )}
          {item.description ? (
            <span className="min-w-0 flex-1">
              <span className={cn("block truncate", item.disabled && "opacity-40")}>{item.label}</span>
              <span className="block whitespace-normal break-words text-xs leading-snug text-neutral-400">
                {item.description}
              </span>
            </span>
          ) : (
            <span className="min-w-0 flex-1 truncate">{item.label}</span>
          )}
        </button>
      ))}
    </div>,
    portalContainer
  );
};
