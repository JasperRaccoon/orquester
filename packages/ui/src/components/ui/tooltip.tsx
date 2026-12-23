import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { cn } from "../../lib/cn";
import { usePortalContainer } from "../../lib/portal-container";
import { Kbd } from "./kbd";

export type TooltipSide = "top" | "bottom" | "left" | "right";

export interface TooltipProps {
  label: string;
  /** The shortcut that does the same thing. */
  shortcut?: string;
  side?: TooltipSide;
  /** One element that takes a ref-less wrapper: the tooltip measures its first child. */
  children: React.ReactElement;
  className?: string;
}

const DWELL_MS = 450;
/** After one tooltip closed, the next opens at once: scanning a toolbar is one question. */
const WARM_MS = 350;
const GAP = 7;
const EDGE = 6;
let lastClosedAt = 0;

/** A phone or tablet: its controls are touched, and a tooltip would only cover what is under it. */
function touchDevice(): boolean {
  return typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
}

function focusShowsTip(target: Element): boolean {
  // `:focus-visible` throws in engines without it (jsdom): no tooltip on focus there.
  try {
    return target.matches(":focus-visible") && !touchDevice();
  } catch {
    return false;
  }
}

export interface TooltipHandlers<E extends Element> {
  onPointerEnter: (event: React.PointerEvent<E>) => void;
  onPointerLeave: () => void;
  onPointerDown: () => void;
  onFocus: (event: React.FocusEvent<E>) => void;
  onBlur: () => void;
}

/**
 * The tooltip's behaviour without a wrapper, for a control that spreads
 * `handlers` on its own element and renders `tip` beside it. `hovered` is true
 * under a mouse, when a native `title` has to stand down.
 */
export function useTooltip<E extends Element>({
  label,
  shortcut,
  side = "bottom"
}: {
  /** Empty: no tooltip. */
  label: string;
  shortcut?: string;
  side?: TooltipSide;
}): { hovered: boolean; handlers: TooltipHandlers<E>; tip: React.ReactNode } {
  const anchor = useRef<Element | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [open, setOpen] = useState<"now" | "eased" | null>(null);
  const [hovered, setHovered] = useState(false);

  const cancel = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  const show = (host: Element) => {
    cancel();
    // A `display: contents` wrapper has no box of its own: its child is the control.
    anchor.current = host.getClientRects().length > 0 ? host : host.firstElementChild;
    const warm = Date.now() - lastClosedAt < WARM_MS;
    timer.current = setTimeout(() => setOpen(warm ? "now" : "eased"), warm ? 0 : DWELL_MS);
  };
  const hide = useCallback(() => {
    cancel();
    setOpen((was) => {
      if (was) lastClosedAt = Date.now();
      return null;
    });
  }, [cancel]);
  useEffect(() => cancel, [cancel]);

  useEffect(() => {
    if (!open) return undefined;
    // Only a scroll that moves the control: a chat following its stream beside it does not.
    const onScroll = (event: Event) => {
      if (event.target instanceof Node && event.target.contains(anchor.current)) hide();
    };
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("keydown", hide, true);
    return () => {
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("keydown", hide, true);
    };
  }, [open, hide]);

  return {
    hovered,
    handlers: {
      onPointerEnter: (event) => {
        if (event.pointerType !== "mouse" || touchDevice()) return;
        setHovered(true);
        show(event.currentTarget);
      },
      onPointerLeave: () => {
        setHovered(false);
        hide();
      },
      onPointerDown: hide,
      onFocus: (event) => {
        if (focusShowsTip(event.target)) show(event.currentTarget);
      },
      onBlur: hide
    },
    tip: open && label ? <Tip anchor={anchor} label={label} shortcut={shortcut} side={side} eased={open === "eased"} /> : null
  };
}

const Tip: React.FC<{
  anchor: React.RefObject<Element | null>;
  label: string;
  shortcut?: string;
  side: TooltipSide;
  eased: boolean;
}> = ({ anchor, label, shortcut, side, eased }) => {
  const ref = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const container = usePortalContainer();

  // Beside its control, on the other side when this one has no room, and always whole on screen.
  useLayoutEffect(() => {
    const target = anchor.current?.getBoundingClientRect();
    const tip = ref.current?.getBoundingClientRect();
    if (!target || !tip) return;
    const above = target.top - GAP - tip.height;
    const below = target.bottom + GAP;
    const before = target.left - GAP - tip.width;
    const after = target.right + GAP;
    const roomBelow = below + tip.height <= window.innerHeight - EDGE;
    const roomAfter = after + tip.width <= window.innerWidth - EDGE;
    const midX = target.left + target.width / 2 - tip.width / 2;
    const midY = target.top + target.height / 2 - tip.height / 2;
    const point =
      side === "left" || side === "right"
        ? { x: (side === "left" && before >= EDGE) || !roomAfter ? before : after, y: midY }
        : { x: midX, y: (side === "top" && above >= EDGE) || !roomBelow ? above : below };
    setAt({
      x: Math.round(Math.max(EDGE, Math.min(point.x, window.innerWidth - tip.width - EDGE))),
      y: Math.round(Math.max(EDGE, Math.min(point.y, window.innerHeight - tip.height - EDGE)))
    });
  }, [anchor, side, label, shortcut]);

  return createPortal(
    <div
      ref={ref}
      aria-hidden
      className={cn(
        "pointer-events-none fixed left-0 top-0 z-[200] flex w-max max-w-[16rem] items-center gap-1.5 rounded-md bg-neutral-100 px-2 py-1 text-xs font-medium text-neutral-900 shadow-lg",
        eased && "animate-fade-in motion-reduce:animate-none"
      )}
      style={at ? { transform: `translate(${at.x}px, ${at.y}px)` } : { visibility: "hidden" }}
    >
      <span className="min-w-0 [overflow-wrap:anywhere]">{label}</span>
      {shortcut && <Kbd className="-mr-0.5 border-transparent bg-neutral-900/10 text-neutral-700">{shortcut}</Kbd>}
    </div>,
    container
  );
};

/**
 * The name of an icon-only control, for a mouse or keyboard focus (never
 * touch). It names; it never carries something found nowhere else. The control
 * keeps its own `aria-label`, so this is hidden from assistive technology.
 * `IconButton` has it built in.
 */
export const Tooltip: React.FC<TooltipProps> = ({ label, shortcut, side, children, className }) => {
  const { handlers, tip } = useTooltip<HTMLSpanElement>({ label, shortcut, side });
  return (
    <span className={cn("contents", className)} {...handlers}>
      {children}
      {tip}
    </span>
  );
};
