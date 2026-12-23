import React from "react";

import { cn } from "../../lib/cn";
import { Glide } from "../ui/glide";
import { Tooltip } from "../ui/tooltip";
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
 * project open): one square toggle per panel, on the shell's frame like the
 * activity bar across from it. The open one's wash slides between them.
 */
export const RightRail: React.FC<RightRailProps> = ({
  open,
  panels = RIGHT_RAIL_PANEL_ORDER,
  onToggle
}) => (
  <div
    role="group"
    aria-label="Side panels"
    className="relative flex w-11 shrink-0 flex-col items-center gap-1 overflow-y-auto pb-2 pt-0.5 [scrollbar-width:none]"
  >
    <Glide active={open} className="rounded-lg bg-accent-solid/15" />
    {panels.map((id) => {
      const { title, Icon } = RIGHT_RAIL_PANEL_REGISTRY[id];
      const active = open === id;
      return (
        <Tooltip key={id} label={active ? `Close ${title}` : title} side="left">
          <button
            type="button"
            aria-label={title}
            aria-pressed={active}
            aria-controls={active ? RIGHT_RAIL_DOCK_ID : undefined}
            data-glide={active ? "" : undefined}
            onClick={() => onToggle(id)}
            className={cn(
              "relative inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-lg transition-colors duration-150 coarse:h-10 coarse:w-10",
              "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
              // The icon gives under the press, not the button: the wash behind it is measured from it.
              "[&>svg]:transition-transform [&>svg]:duration-150 active:[&>svg]:scale-90 motion-reduce:active:[&>svg]:scale-100",
              active
                ? "text-accent"
                : "text-neutral-400 can-hover:hover:bg-neutral-800/60 can-hover:hover:text-neutral-100"
            )}
          >
            <Icon size={18} strokeWidth={1.75} aria-hidden />
          </button>
        </Tooltip>
      );
    })}
  </div>
);
