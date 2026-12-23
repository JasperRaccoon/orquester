import React from "react";
import { ArrowDown, ArrowUp } from "lucide-react";

import { cn } from "../../../lib/cn";
import { ActivityPulse } from "../../ui/activity-pulse";

/**
 * The way around a conversation while its end is out of view: back to what the
 * user last asked, or down to the end, which also re-arms live-follow (nothing
 * else scrolls the user back on its own). While the turn runs, the pulse says
 * there is something down there to go back to.
 *
 * `pointer-events-none` on the positioning wrapper, so the invisible band
 * around the pill never takes a click meant for the text under it.
 */
export function JumpControls({
  visible,
  working,
  bottom,
  onPrevious,
  onEnd
}: {
  visible: boolean;
  working: boolean;
  /** Distance from the container's bottom edge in px: the composer overlay's height. */
  bottom: number;
  /** Absent: the list holds no message of the user's. */
  onPrevious?: (() => void) | undefined;
  onEnd: () => void;
}): React.ReactElement | null {
  if (!visible) return null;
  const button =
    "ac-press inline-flex h-7 items-center justify-center gap-1.5 rounded-full text-xs font-medium text-neutral-300 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50 active:bg-neutral-800 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:h-10";
  // Keep the composer's caret where it is: these move the view, not the focus.
  const keepFocus = (event: React.PointerEvent): void => event.preventDefault();
  return (
    <div className="pointer-events-none absolute inset-x-0 z-30 flex justify-center py-2" style={{ bottom }}>
      <div className="ac-banner-enter pointer-events-auto flex items-center rounded-full bg-neutral-900 p-0.5 shadow-lg ring-1 ring-neutral-700/80">
        {onPrevious ? (
          <button
            type="button"
            aria-label="Go to your previous message"
            title="Go to your previous message"
            onClick={onPrevious}
            onPointerDown={keepFocus}
            className={cn(button, "w-8 coarse:w-11")}
          >
            <ArrowUp size={14} strokeWidth={1.8} aria-hidden />
          </button>
        ) : null}
        <button
          type="button"
          aria-label="Scroll to end"
          onClick={onEnd}
          onPointerDown={keepFocus}
          className={cn(button, "px-3 coarse:px-4", onPrevious && "ps-2 coarse:ps-2.5")}
        >
          {working ? <ActivityPulse size={10} /> : <ArrowDown size={14} strokeWidth={1.8} aria-hidden />}
          Scroll to end
        </button>
      </div>
    </div>
  );
}
