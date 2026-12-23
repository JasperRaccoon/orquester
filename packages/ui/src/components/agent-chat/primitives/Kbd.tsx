import React from "react";
import { cn } from "../../../lib/cn";
import { shortcutKeys } from "./shortcut";

export interface KbdProps {
  /**
   * A platform-neutral chord — `"mod+k"`, `"shift+enter"` — rendered as one
   * cap per key. Mutually exclusive with `children`.
   */
  combo?: string;
  /** Literal cap contents, when the key is not expressible as a chord. */
  children?: React.ReactNode;
  /**
   * `plain` drops the cap entirely and renders bare tabular digits — what the
   * approval and question cards use for their 1–9 answer shortcuts, where a
   * row of nine outlined caps would out-shout the options they belong to.
   * *T3: apps/web/src/components/chat/ComposerPendingUserInputPanel.tsx:268-272*
   */
  variant?: "cap" | "plain";
  className?: string;
}

const CAP =
  "inline-flex h-[1.125rem] min-w-[1.125rem] shrink-0 select-none items-center justify-center rounded border border-neutral-700/80 px-1 " +
  "font-sans text-micro font-medium leading-none text-neutral-400 coarse:hidden";

const PLAIN =
  "inline-flex h-5 w-5 select-none items-center justify-center " +
  "font-sans text-micro font-medium tabular-nums text-neutral-500";

/**
 * A keyboard hint.
 *
 * Deliberately quiet — an outline, the app's `ui/Kbd` look: a shortcut hint is
 * a reward for looking, not a call to action. `pointer-events-none` because a
 * cap is never the thing you click — the control beside it is — and hidden
 * where the pointer is a finger, which has no keys to press.
 * *T3: apps/web/src/components/ui/kbd.tsx:9*
 */
export function Kbd({ combo, children, variant = "cap", className }: KbdProps): React.ReactElement {
  const base = variant === "cap" ? CAP : PLAIN;
  if (combo === undefined) {
    return <kbd className={cn("pointer-events-none", base, className)}>{children}</kbd>;
  }
  const keys = shortcutKeys(combo);
  return (
    <span className="pointer-events-none inline-flex items-center gap-1">
      {keys.map((key, index) => (
        <kbd key={`${key}-${index}`} className={cn(base, className)}>
          {key}
        </kbd>
      ))}
    </span>
  );
}
