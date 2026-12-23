import React, { useEffect, useReducer, useRef } from "react";
import { X } from "lucide-react";
import { cn } from "../../lib/cn";
import { Button } from "../ui/button";
import { IconButton } from "../ui/icon-button";
import type { AutoDismissHold } from "./use-auto-dismiss";

/** How long a dismissed toast stays drawn, folding away so the ones under it move up. */
const EXIT_MS = 200;

/** Whether the user asked for less motion (or there is no way to know: no motion). */
function reducedMotion(): boolean {
  return typeof window === "undefined" || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches !== false;
}

/**
 * What a toast draws: `value` while there is one, and the last one for a
 * moment after it is gone, so the card leaves instead of vanishing.
 */
export function useLingering<T>(value: T | null): { shown: T | null; leaving: boolean } {
  const last = useRef<T | null>(null);
  const [, redraw] = useReducer((count: number) => count + 1, 0);
  const present = value !== null;
  if (present) last.current = value;
  useEffect(() => {
    if (present || last.current === null) return undefined;
    const forget = () => {
      last.current = null;
      redraw();
    };
    if (reducedMotion()) {
      forget();
      return undefined;
    }
    const timer = setTimeout(forget, EXIT_MS);
    return () => clearTimeout(timer);
  }, [present]);
  return { shown: value ?? last.current, leaving: !present && last.current !== null };
}

export interface ToastProps {
  /** The state's icon, coloured by the caller (`text-warn`…): the card itself stays neutral. */
  icon: React.ReactNode;
  title: React.ReactNode;
  /** One more line, when the title does not say it all. */
  message?: string | null;
  action?: { label: string; onClick: () => void; title?: string } | null;
  /** A quiet second control beside the action (a "Details" toggle). */
  aside?: React.ReactNode;
  onDismiss?: () => void;
  /** Folding away (`useLingering`). */
  leaving?: boolean;
  /** Keeps the toast up while it is pointed at or focused (`useAutoDismiss`). */
  hold?: AutoDismissHold;
  /** Unfolded under the line, on the same card. */
  children?: React.ReactNode;
}

/**
 * One toast: an icon, a line that says what happened, and the one thing to do
 * about it. Placement and order belong to `ToastStack`.
 */
export const Toast: React.FC<ToastProps> = ({
  icon,
  title,
  message,
  action,
  aside,
  onDismiss,
  leaving = false,
  hold,
  children
}) => (
  <div
    className={cn(
      "grid w-full transition-[grid-template-rows,opacity] duration-200 ease-out-expo motion-reduce:transition-none",
      leaving ? "grid-rows-[0fr] opacity-0" : "grid-rows-[1fr]"
    )}
  >
    <div className={cn("min-h-0 min-w-0", leaving && "overflow-hidden")}>
      <div className="pb-2">
        <div
          {...hold}
          className={cn(
            "rounded-xl border border-neutral-700/80 bg-neutral-900 shadow-xl animate-toast-in motion-reduce:animate-none",
            leaving ? "pointer-events-none" : "pointer-events-auto"
          )}
        >
          <div role="status" className="flex items-start gap-2.5 py-2 pl-3 pr-1.5">
            <span className="flex h-7 shrink-0 items-center coarse:h-10">{icon}</span>
            <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
              <div className="min-w-0 flex-auto py-1 coarse:py-2.5">
                <p className="text-ui font-medium text-neutral-100">{title}</p>
                {message ? (
                  <p className="line-clamp-3 text-xs text-neutral-400" title={message}>
                    {message}
                  </p>
                ) : null}
              </div>
              {aside || action ? (
                <div className="flex shrink-0 items-center gap-1">
                  {action ? (
                    <Button variant="secondary" size="sm" title={action.title} onClick={action.onClick}>
                      {action.label}
                    </Button>
                  ) : null}
                  {aside}
                </div>
              ) : null}
            </div>
            {onDismiss ? (
              <IconButton label="Dismiss" onClick={onDismiss} className="text-neutral-500">
                <X size={14} aria-hidden />
              </IconButton>
            ) : (
              <span className="w-1 shrink-0" aria-hidden />
            )}
          </div>
          {children}
        </div>
      </div>
    </div>
  </div>
);
