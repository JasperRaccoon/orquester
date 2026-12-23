import React from "react";
import { Hand } from "lucide-react";

import { cn } from "../../lib/cn";
import { ActivityPulse } from "../ui/activity-pulse";

export interface ControlPillProps {
  /** Who drives the remote screen now. */
  tone: "agent" | "user";
  text: string;
  action: { label: string; ariaLabel?: string };
  busy: boolean;
  onAction: () => void;
  /** Take the row's width, the button at its end. */
  fill?: boolean;
  /** The controller as the machine names it, for scripts and tests. */
  controller?: string;
}

/**
 * Who controls a remote screen (a desktop, a phone), and the button that hands
 * it over: the moving bars while an agent works, a hand while you do.
 */
export const ControlPill: React.FC<ControlPillProps> = ({ tone, text, action, busy, onAction, fill = false, controller = tone }) => {
  const agent = tone === "agent";
  return (
    <div
      className={cn(
        "pointer-events-auto inline-flex h-7 min-w-0 shrink items-center gap-2 rounded-md pl-2.5 pr-0.5 text-xs transition-colors duration-200 coarse:h-10 coarse:pr-1",
        fill ? "flex-1" : "max-w-[19rem]",
        agent ? "bg-accent-solid/15" : "bg-neutral-800/60"
      )}
      role="status"
      data-controller={controller}
      title={text}
    >
      {agent ? <ActivityPulse size={11} /> : <Hand size={13} aria-hidden className="shrink-0 text-neutral-400" />}
      <span className={cn("min-w-0 truncate font-medium", agent ? "text-accent" : "text-neutral-200", fill && "flex-1")}>{text}</span>
      <button
        type="button"
        disabled={busy}
        aria-label={action.ariaLabel}
        // A press keeps the keyboard on the screen it was typing into.
        onPointerDown={(event) => event.preventDefault()}
        onClick={onAction}
        className={cn(
          "h-6 shrink-0 rounded px-2 text-xs font-medium transition-colors focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:opacity-50 coarse:h-8 coarse:px-3",
          agent
            ? "bg-accent-solid text-accent-ink can-hover:hover:bg-accent-solid-hover"
            : "bg-neutral-700 text-neutral-100 can-hover:hover:bg-neutral-600"
        )}
      >
        {action.label}
      </button>
    </div>
  );
};
