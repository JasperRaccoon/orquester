import React from "react";

import { formatRowTimestamp, formatRowTimestampTooltip } from "./timestamp-format";

/**
 * The hover-revealed timestamp.
 *
 * **There is no transition here, on purpose.** It swaps `absolute → static` on
 * hover, so a hidden timestamp occupies no layout and a fading one can never
 * overlap the text it sits beside mid-transition. It is also placed *before*
 * any trailing disclosure control, so revealing the time never moves the
 * chevron. *T3: `MessagesTimeline.tsx:2321-2323`.*
 */
export function TimelineRowTimestamp({ createdAt }: { createdAt: string }): React.ReactElement | null {
  const label = formatRowTimestamp(createdAt);
  if (label.length === 0) return null;
  return (
    <span
      title={formatRowTimestampTooltip(createdAt)}
      className="ac-tabular pointer-events-none absolute me-1 shrink-0 whitespace-nowrap rounded-md text-xs text-neutral-500 opacity-0 group-hover/timeline-row:pointer-events-auto group-hover/timeline-row:static group-hover/timeline-row:opacity-100 group-focus-within/timeline-row:pointer-events-auto group-focus-within/timeline-row:static group-focus-within/timeline-row:opacity-100"
    >
      {label}
    </span>
  );
}
