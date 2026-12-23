import React, { useEffect, useLayoutEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";
import { useBackClose } from "../../hooks/use-back-close";
import { useViewportHeight } from "../../hooks/use-viewport-height";
import { cn } from "../../lib/cn";
import { openTrackedLayer } from "../../lib/open-layers";
import { usePortalContainer } from "../../lib/portal-container";
import { IconButton } from "./icon-button";
import { isLeaving, leave } from "./leave";

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  /** A click on the backdrop; `onClose` when absent (a dialog with unsaved edits may ignore it). */
  onBackdropClick?: () => void;
  children: React.ReactNode;
  className?: string;
  /** The dialog's accessible name, where no visible heading gives it one. */
  ariaLabel?: string;
}

/**
 * Open modals in the order they opened. Every modal listens for Escape on
 * `document`, and a listener cannot stop another one on the same node, so a
 * dialog opened from inside another (a confirm inside Settings) would close
 * both on one keypress; only the topmost acts on it.
 */
const escapeStack: object[] = [];

/**
 * Centered modal dialog rendered in a portal; closes on backdrop click / Escape.
 * An open layer while it is up (`openTrackedLayer`), so the app-level key
 * handlers that run before its `document` listener leave its Escape to it.
 *
 * Its Escape is its own only while it is the newest open layer: a menu opened
 * inside it, or an editor drawn over it that is not a `Modal` (the agent-config
 * editor over Settings), takes that Escape and the modal stays. Which layer is
 * newest is read in the capture phase, before any handler runs — a menu that
 * closes on the same key has already let go of its layer by the time the
 * bubbling listener here runs.
 *
 * On a phone, Back closes it too (`useBackClose`): one modal at a time, the
 * newest first.
 */
export const Modal: React.FC<ModalProps> = ({ open, onClose, onBackdropClick, children, className, ariaLabel }) => {
  const layerRef = useRef<{ release: () => void; isTopmost: () => boolean } | null>(null);
  const portalContainer = usePortalContainer();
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
  const dialogRef = useRef<HTMLDivElement | null>(null);
  // What had focus when the modal opened. Read while rendering, before the
  // dialog mounts: a field inside it autofocuses before any effect runs.
  const openerRef = useRef<HTMLElement | null>(null);
  if (!open) {
    openerRef.current = null;
  } else if (openerRef.current === null && typeof document !== "undefined") {
    const active = document.activeElement;
    openerRef.current = active instanceof HTMLElement && active !== document.body ? active : null;
  }
  // Give focus back to what opened the modal (the WAI-ARIA dialog pattern). A
  // modal that closed leaving focus on <body> hands the next bare Escape to
  // the visible chat, which interrupts its running turn. Decided a tick after
  // the close: a StrictMode rehearsal leaves the dialog in place (nothing to
  // do), a caller that moved focus on purpose keeps it, and an opener that is
  // gone (the card a Delete removed) is not revived.
  useLayoutEffect(() => {
    if (!open) return undefined;
    const dialog = dialogRef.current;
    const opener = openerRef.current;
    return () => {
      setTimeout(() => {
        if (dialog?.isConnected && !isLeaving(dialog)) return;
        const active = document.activeElement;
        if (active !== null && active !== document.body) return;
        if (opener?.isConnected) opener.focus({ preventScroll: true });
      }, 0);
    };
  }, [open]);
  const escapeToken = useRef({});
  // Keyed on `open` alone: `onClose` is usually a fresh closure each render,
  // and re-registering on every parent render would reorder the stack.
  useEffect(() => {
    if (!open) return undefined;
    const token = escapeToken.current;
    escapeStack.push(token);
    return () => {
      const at = escapeStack.lastIndexOf(token);
      if (at >= 0) escapeStack.splice(at, 1);
    };
  }, [open]);
  useEffect(() => {
    if (!open) {
      return;
    }
    let newestAtPress = false;
    const onCapture = (e: KeyboardEvent) => {
      if (e.key === "Escape") newestAtPress = layerRef.current?.isTopmost() ?? false;
    };
    const onKey = (e: KeyboardEvent) =>
      e.key === "Escape" &&
      newestAtPress &&
      escapeStack[escapeStack.length - 1] === escapeToken.current &&
      onClose();
    document.addEventListener("keydown", onCapture, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onCapture, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  return createPortal(
    <ModalSurface dialogRef={dialogRef} onBackdrop={onBackdropClick ?? onClose} className={className} ariaLabel={ariaLabel}>
      {children}
    </ModalSurface>,
    portalContainer
  );
};

/** What keyboard focus may land on inside the dialog (Tab's ring). */
const FOCUSABLE = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled]):not([type='hidden'])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[contenteditable='true']",
  "[tabindex]:not([tabindex='-1'])"
].join(", ");

/** The focused element as the dialog's own root sees it (a shadow root — the embedded chat — has its own). */
function activeIn(node: Node): Element | null {
  const root = node.getRootNode() as Document | ShadowRoot;
  return root.activeElement ?? null;
}

/**
 * The open modal's backdrop and box. Mounted only while open, so the viewport
 * listener below exists only for a modal on screen.
 *
 * Sized to the *visual* viewport like the app shell (`AppWrapper`): a phone's
 * keyboard shrinks the backdrop, and the box (`max-h-full`, scrolling inside)
 * stays above it instead of under it. The padding keeps clear of the notch and
 * home indicator and grows with the height (~92% box on a desktop).
 * `my-auto` rather than `items-center` centres it: a box a caller made taller
 * than the room left scrolls the backdrop from its top instead of losing it.
 */
const ModalSurface: React.FC<{
  dialogRef: React.MutableRefObject<HTMLDivElement | null>;
  onBackdrop: () => void;
  className?: string;
  ariaLabel?: string;
  children: React.ReactNode;
}> = ({ dialogRef, onBackdrop, className, ariaLabel, children }) => {
  const height = useViewportHeight();
  const backdropRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const backdrop = backdropRef.current;
    const dialog = dialogRef.current;
    return () => leave(backdrop, 130, [[backdrop, { opacity: 0 }], [dialog, { transform: "translateY(4px)" }]]);
  }, [dialogRef]);

  // Focus starts inside the dialog: a field that autofocused keeps it,
  // otherwise the box itself takes it, so Tab walks the dialog and a screen
  // reader announces it — never the page behind.
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (dialog && !dialog.contains(activeIn(dialog))) dialog.focus({ preventScroll: true });
  }, [dialogRef]);

  // Tab and Shift+Tab wrap inside the dialog instead of walking out into the
  // app behind it (a portaled menu opened from it handles its own keys).
  const trapTab = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Tab" || event.defaultPrevented) return;
    const dialog = dialogRef.current;
    if (!dialog || !(event.target instanceof Node) || !dialog.contains(event.target)) return;
    const stops = Array.from(dialog.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
      (el) => el.getClientRects().length > 0
    );
    if (stops.length === 0) {
      event.preventDefault();
      return;
    }
    const first = stops[0];
    const last = stops[stops.length - 1];
    const active = activeIn(dialog);
    if (event.shiftKey && (active === first || active === dialog)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  };

  return (
    <div
      ref={backdropRef}
      style={height ? { height } : undefined}
      className={cn(
        "app-no-drag fixed inset-x-0 top-0 z-[100] flex h-[100dvh] justify-center overflow-y-auto overscroll-contain",
        "bg-black/65 animate-fade-in motion-reduce:animate-none [[data-mode=light]_&]:bg-black/35",
        // Vertical room scales with the height (≈15px on a landscape phone,
        // ≈36px on a desktop); sideways it is a phone's 12px or 24px.
        "pb-[max(env(safe-area-inset-bottom),clamp(0.5rem,4dvh,3rem))]",
        "pt-[max(env(safe-area-inset-top),clamp(0.5rem,4dvh,3rem))]",
        "px-[max(0.75rem,env(safe-area-inset-left),env(safe-area-inset-right))]",
        "sm:px-[max(1.5rem,env(safe-area-inset-left),env(safe-area-inset-right))]"
      )}
      onMouseDown={onBackdrop}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={ariaLabel}
        tabIndex={-1}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={trapTab}
        className={cn(
          "my-auto flex max-h-full w-full max-w-3xl overflow-hidden rounded-2xl border border-neutral-800 bg-neutral-900 shadow-2xl",
          "outline-none animate-pop-in motion-reduce:animate-none",
          className
        )}
      >
        {children}
      </div>
    </div>
  );
};

export const ModalCloseButton: React.FC<{ onClose: () => void }> = ({ onClose }) => (
  // A finger gets a 40px target; the header keeps its height (negative margin).
  <IconButton type="button" label="Close" onClick={onClose} className="coarse:-m-1.5">
    <X size={16} />
  </IconButton>
);
