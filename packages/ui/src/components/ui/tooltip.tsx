import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { cn } from "../../lib/cn";
import { usePortalContainer } from "../../lib/portal-container";
import { Kbd } from "./kbd";

export interface TooltipProps {
  label: string;
  /** The shortcut that does the same thing. */
  shortcut?: string;
  side?: "top" | "bottom" | "left" | "right";
  /** One element that takes a ref-less wrapper: the tooltip measures its first child. */
  children: React.ReactElement;
  className?: string;
}

const DWELL_MS = 450;
/** After one tooltip closed, the next opens at once: scanning a toolbar is one question. */
const WARM_MS = 350;
const GAP = 7;
let lastClosedAt = 0;

/**
 * The name of an icon-only control, for a mouse or keyboard focus (never
 * touch). It names; it never carries something found nowhere else. The control
 * keeps its own `aria-label`, so this is hidden from assistive technology.
 */
export const Tooltip: React.FC<TooltipProps> = ({ label, shortcut, side = "bottom", children, className }) => {
  const hostRef = useRef<HTMLSpanElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState<{ x: number; y: number } | null>(null);
  const container = usePortalContainer();

  const cancel = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
  }, []);
  const show = useCallback(
    (delay: number) => {
      cancel();
      timer.current = setTimeout(() => setOpen(true), Date.now() - lastClosedAt < WARM_MS ? 0 : delay);
    },
    [cancel]
  );
  const hide = useCallback(() => {
    cancel();
    setOpen((was) => {
      if (was) lastClosedAt = Date.now();
      return false;
    });
  }, [cancel]);
  useEffect(() => cancel, [cancel]);

  useEffect(() => {
    if (!open) return undefined;
    window.addEventListener("scroll", hide, true);
    window.addEventListener("keydown", hide, true);
    return () => {
      window.removeEventListener("scroll", hide, true);
      window.removeEventListener("keydown", hide, true);
    };
  }, [open, hide]);

  useLayoutEffect(() => {
    if (!open) return setAt(null);
    const target = hostRef.current?.firstElementChild?.getBoundingClientRect();
    const tip = tipRef.current?.getBoundingClientRect();
    if (!target || !tip) return undefined;
    const midX = target.left + target.width / 2 - tip.width / 2;
    const midY = target.top + target.height / 2 - tip.height / 2;
    const fitsBelow = target.bottom + GAP + tip.height < window.innerHeight;
    const fitsAbove = target.top - GAP - tip.height > 0;
    const vertical = (side === "top" && fitsAbove) || (side === "bottom" && !fitsBelow) ? target.top - GAP - tip.height : target.bottom + GAP;
    const point =
      side === "left"
        ? { x: target.left - GAP - tip.width, y: midY }
        : side === "right"
          ? { x: target.right + GAP, y: midY }
          : { x: midX, y: vertical };
    setAt({
      x: Math.round(Math.min(Math.max(6, point.x), window.innerWidth - tip.width - 6)),
      y: Math.round(Math.min(Math.max(6, point.y), window.innerHeight - tip.height - 6))
    });
    return undefined;
  }, [open, side, label]);

  return (
    <span
      ref={hostRef}
      className={cn("contents", className)}
      onPointerEnter={(event) => event.pointerType === "mouse" && show(DWELL_MS)}
      onPointerLeave={hide}
      onPointerDown={hide}
      onFocus={(event) => {
        // `:focus-visible` throws in engines without it (jsdom): no tooltip there.
        try {
          if (event.target.matches(":focus-visible")) show(DWELL_MS);
        } catch {
          /* no tooltip on focus */
        }
      }}
      onBlur={hide}
    >
      {children}
      {open &&
        createPortal(
          <div
            ref={tipRef}
            aria-hidden
            className={cn(
              "pointer-events-none fixed left-0 top-0 z-[200] flex max-w-[16rem] items-center gap-1.5 rounded-md bg-neutral-100 px-2 py-1 text-xs font-medium text-neutral-900 shadow-lg",
              "animate-fade-in motion-reduce:animate-none"
            )}
            style={at ? { transform: `translate(${at.x}px, ${at.y}px)` } : { visibility: "hidden" }}
          >
            <span className="min-w-0 [overflow-wrap:anywhere]">{label}</span>
            {shortcut && <Kbd className="border-neutral-400/50 text-neutral-600">{shortcut}</Kbd>}
          </div>,
          container
        )}
    </span>
  );
};
