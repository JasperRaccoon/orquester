import React from "react";

import { cn } from "../../lib/cn";
import {
  RIGHT_RAIL_DOCK_ID,
  RIGHT_RAIL_PANEL_ORDER,
  RIGHT_RAIL_PANEL_REGISTRY
} from "./panels";
import type { DockPanelId } from "./types";

export interface RightRailProps {
  /** The docked panel, or `null` with the dock closed. */
  open: DockPanelId | null;
  /** The panels to offer, top to bottom (default: all of `RIGHT_RAIL_PANEL_ORDER`). */
  panels?: readonly DockPanelId[];
  /** A button was clicked: open its panel, switch to it, or close it when it is the open one. */
  onToggle: (id: DockPanelId) => void;
}

/**
 * The thin icon column at the right edge, below the top bar (desktop, with a
 * project open): one square toggle per panel. The active one reads as pressed
 * — a raised square with a ring — and the others stay muted until hovered.
 * Same surface as the left sidebar.
 */
export const RightRail: React.FC<RightRailProps> = ({
  open,
  panels = RIGHT_RAIL_PANEL_ORDER,
  onToggle
}) => (
  <div
    role="group"
    aria-label="Side panels"
    className="flex w-11 shrink-0 flex-col items-center gap-1 overflow-y-auto border-l border-neutral-800 bg-neutral-900/40 py-2 short:py-1"
  >
    {panels.map((id) => {
      const { title, Icon } = RIGHT_RAIL_PANEL_REGISTRY[id];
      const active = open === id;
      return (
        <button
          key={id}
          type="button"
          aria-label={title}
          title={title}
          aria-pressed={active}
          aria-controls={active ? RIGHT_RAIL_DOCK_ID : undefined}
          onClick={() => onToggle(id)}
          className={cn(
            "inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg transition-[color,background-color,transform] duration-150 coarse:h-10 coarse:w-10",
            "focus:outline-none focus-visible:ring-1 focus-visible:ring-neutral-500 active:scale-95 motion-reduce:active:scale-100",
            active
              ? "bg-neutral-800 text-neutral-100 ring-1 ring-neutral-700"
              : "text-neutral-500 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-200"
          )}
        >
          <Icon size={17} aria-hidden />
        </button>
      );
    })}
  </div>
);
