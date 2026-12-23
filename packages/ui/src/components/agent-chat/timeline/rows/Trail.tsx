import React from "react";

import { cn } from "../../../../lib/cn";
import { ActivityPulse } from "../../../ui/activity-pulse";
import { DisclosureChevron } from "../../primitives";
import type { RowGlyphName } from "../row-chrome";
import { WorkEntryIcon } from "./icons";

// ---------------------------------------------------------------------------
// The trail — the one row shape every activity surface reuses
// ---------------------------------------------------------------------------

/**
 * Everything the agent did reads as one trail beside its prose: a 16px slot
 * whose glyph sits on the text's left edge, 10px, the label. A row's body
 * starts under its label (`TRAIL_INDENT`), and so do the rows of a group.
 */
export const TRAIL_LINE =
  "group/timeline-row relative flex min-h-7 w-full min-w-0 items-center gap-2.5 rounded-md px-1.5 py-1 text-left text-ui coarse:min-h-9";
export const TRAIL_PRESS =
  "cursor-pointer select-none transition-colors duration-150 can-hover:hover:bg-neutral-900 active:bg-neutral-900 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent";
/** Row padding, slot and gap: where a label starts. */
export const TRAIL_INDENT = "ms-8";

export function TrailSlot({
  iconName,
  live = false,
  failed = false,
  className
}: {
  iconName: RowGlyphName;
  live?: boolean;
  failed?: boolean;
  className?: string;
}): React.ReactElement {
  return (
    <span
      className={cn("flex h-5 w-4 shrink-0 items-center justify-center text-neutral-500", className)}
      role={failed ? "img" : undefined}
      aria-label={failed ? "Tool call failed" : undefined}
    >
      {/* Running now is the pulse; what it was, once it has settled. */}
      {live ? <ActivityPulse size={11} /> : <WorkEntryIcon name={iconName} size={14} />}
    </span>
  );
}

/** Beside the label, and quiet until the row is under the pointer; always there on touch and while open. */
export function TrailChevron({ open, className }: { open: boolean; className?: string }): React.ReactElement {
  return (
    <span
      className={cn(
        "-ms-1.5 flex h-5 shrink-0 items-center transition-opacity duration-150",
        !open &&
          "can-hover:opacity-0 can-hover:group-hover/timeline-row:opacity-100 can-hover:group-focus-visible/timeline-row:opacity-100",
        className
      )}
    >
      <DisclosureChevron open={open} />
    </span>
  );
}

/** The one mark of a call that failed, in the danger tone and nothing else around it. */
export function FailedMark(): React.ReactElement {
  return (
    <span aria-hidden className="shrink-0 text-xs leading-5 text-danger">
      failed
    </span>
  );
}
