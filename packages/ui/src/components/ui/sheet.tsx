import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackClose } from "../../hooks/use-back-close";
import { useViewportHeight } from "../../hooks/use-viewport-height";
import { cn } from "../../lib/cn";
import { openTrackedLayer } from "../../lib/open-layers";
import { usePortalContainer } from "../../lib/portal-container";
import { DropdownContext } from "./dropdown";
import { leave } from "./leave";

export interface BottomSheetProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  /** The dialog's accessible name, for a sheet without a visible `title`. */
  label?: string;
  children: React.ReactNode;
}

/** How far the grab handle must be pulled down before a release closes the sheet. */
const DISMISS_PX = 96;
/** A quick flick closes it from a shorter pull (px per ms). */
const DISMISS_VELOCITY = 0.5;

/**
 * Mobile bottom sheet: slides up from the bottom, full-width, large touch
 * targets, respects the safe-area insets. Provides DropdownContext so the same
 * DropdownItem/Label/Separator render here as in a desktop dropdown. An open
 * layer while it is up: its Escape is its own while it is the newest layer (a
 * dropdown or confirm opened from it takes that Escape first), and so is the
 * phone's Back (`useBackClose`). Pulling its handle down dismisses it.
 */
export const BottomSheet: React.FC<BottomSheetProps> = ({ open, onClose, title, label, children }) => {
  const layerRef = useRef<{ release: () => void; isTopmost: () => boolean } | null>(null);
  useEffect(() => {
    if (!open) return undefined;
    const layer = openTrackedLayer();
    layerRef.current = layer;
    return () => {
      layer.release();
      if (layerRef.current === layer) layerRef.current = null;
    };
  }, [open]);
  useBackClose(open, onClose);
  const portalContainer = usePortalContainer();
  useEffect(() => {
    if (!open) {
      return;
    }
    // Which layer is newest is read in the capture phase, before any handler
    // runs: a menu opened from the sheet that closes on the same key still
    // holds its layer then, so the sheet stays. The sheet acts in that same
    // phase: the sheet itself does not take focus, and a focused terminal
    // behind it swallows Escape before any bubbling listener would see it
    // (it would also have sent the key to the shell).
    const onCapture = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !(layerRef.current?.isTopmost() ?? false)) return;
      e.stopPropagation();
      onClose();
    };
    document.addEventListener("keydown", onCapture, true);
    return () => document.removeEventListener("keydown", onCapture, true);
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  return createPortal(
    <SheetSurface onClose={onClose} title={title} label={label}>
      {children}
    </SheetSurface>,
    portalContainer
  );
};

/**
 * The open sheet. Mounted only while open (its viewport listener with it), and
 * sized to the visual viewport like the app shell, so a field inside it stays
 * above a phone's keyboard.
 */
const SheetSurface: React.FC<Omit<BottomSheetProps, "open">> = ({ onClose, title, label, children }) => {
  const height = useViewportHeight();
  const [pull, setPull] = useState(0);
  const drag = useRef<{ y: number; t: number } | null>(null);
  // It leaves the way it came, from wherever a pull left it.
  const surfaceRef = useRef<HTMLDivElement>(null);
  const scrimRef = useRef<HTMLDivElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const [surface, scrim, panel] = [surfaceRef.current, scrimRef.current, panelRef.current];
    return () => leave(surface, 190, [[scrim, { opacity: 0 }], [panel, { transform: "translateY(100%)" }]]);
  }, []);

  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.pointerType === "mouse" && e.button !== 0) return;
    drag.current = { y: e.clientY, t: e.timeStamp };
    e.currentTarget.setPointerCapture?.(e.pointerId);
  };
  const onPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return;
    setPull(Math.max(0, e.clientY - drag.current.y));
  };
  const endDrag = (e: React.PointerEvent<HTMLDivElement>, cancelled: boolean) => {
    const start = drag.current;
    if (!start) return;
    drag.current = null;
    const distance = Math.max(0, e.clientY - start.y);
    const velocity = distance / Math.max(1, e.timeStamp - start.t);
    if (!cancelled && (distance > DISMISS_PX || (distance > 24 && velocity > DISMISS_VELOCITY))) {
      onClose();
      return;
    }
    setPull(0);
  };

  return (
    // NB: the wrapper is `overflow-hidden` (it clips the extra vw `w-screen`
    // adds when a scrollbar is present), so anything that must escape the sheet
    // box — a dropdown panel, tooltip, confirm dialog — has to portal to
    // the portal container rather than render inline here.
    <div
      ref={surfaceRef}
      style={height ? { height } : undefined}
      className="fixed inset-x-0 top-0 z-[110] flex h-[100dvh] flex-col justify-end overflow-hidden"
      onMouseDown={onClose}
    >
      <div
        ref={scrimRef}
        className="absolute inset-0 bg-black/65 animate-fade-in motion-reduce:animate-none [[data-mode=light]_&]:bg-black/35"
        style={pull > 0 ? { opacity: Math.max(0.2, 1 - pull / 400) } : undefined}
      />
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-label={label ?? title}
        onMouseDown={(e) => e.stopPropagation()}
        style={pull > 0 ? { transform: `translateY(${pull}px)` } : undefined}
        className={cn(
          // Full-bleed: `w-screen max-w-none` pins the sheet to the viewport
          // edges even when a caller's tree constrains widths (the wrapper
          // clips the extra vw a desktop scrollbar would add).
          "relative flex w-screen max-w-none flex-col",
          "max-h-[min(85%,calc(100%-max(1rem,env(safe-area-inset-top))))]",
          "rounded-t-2xl border-t border-neutral-800 bg-neutral-900 shadow-2xl",
          "animate-sheet-in motion-reduce:animate-none",
          // Springs back from a released pull; follows the finger while held.
          drag.current === null && "transition-transform duration-200 ease-out motion-reduce:transition-none"
        )}
      >
        {/* Grab handle: pull it down to dismiss. Touch-action none, so the
            pull is the sheet's and never a page scroll. */}
        <div
          aria-hidden
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => endDrag(e, false)}
          onPointerCancel={(e) => endDrag(e, true)}
          className="flex shrink-0 cursor-grab touch-none items-center justify-center pb-2 pt-2.5 active:cursor-grabbing"
        >
          <span className="h-1 w-9 rounded-full bg-neutral-600" />
        </div>
        <div
          className={cn(
            "min-h-0 flex-1 overflow-y-auto overscroll-contain",
            "pb-[max(0.5rem,env(safe-area-inset-bottom))]",
            "pl-[env(safe-area-inset-left)] pr-[env(safe-area-inset-right)]"
          )}
        >
          {title && (
            <p className="truncate px-4 pb-2 text-read font-medium text-neutral-100" title={title}>
              {title}
            </p>
          )}
          <div className="px-2 pb-2 text-read">
            <DropdownContext.Provider value={{ close: onClose }}>{children}</DropdownContext.Provider>
          </div>
        </div>
      </div>
    </div>
  );
};
