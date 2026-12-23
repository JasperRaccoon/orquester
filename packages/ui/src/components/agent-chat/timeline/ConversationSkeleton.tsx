import React from "react";

import { Skeleton } from "../../ui";

/** One paragraph's lines, uneven as text is. */
const Lines: React.FC<{ widths: readonly string[] }> = ({ widths }) => (
  <div className="ac-text flex flex-col gap-3">
    {widths.map((width, index) => (
      <Skeleton key={index} className={width} />
    ))}
  </div>
);

/**
 * A conversation on its way: the shape of a turn (what you wrote, what was
 * answered) rather than "No messages yet.", which would be a claim nobody can
 * make before the thread has been read. It waits a moment before it shows, so
 * a thread that opens at once never flashes it.
 */
export function ConversationSkeleton(): React.ReactElement {
  return (
    <div role="status" aria-label="Loading the conversation" className="ac-skeleton-wait">
      <div className="ac-column ac-skeleton flex flex-col gap-8 pt-6">
        <div className="ac-card-edge flex justify-end">
          <Skeleton className="h-[4.25rem] w-3/5 rounded-2xl bg-neutral-800/50" />
        </div>
        <Lines widths={["w-11/12", "w-4/5", "w-3/5"]} />
        <div className="ac-card-edge">
          <Skeleton className="h-28 w-full rounded-lg bg-neutral-800/40" />
        </div>
        <Lines widths={["w-10/12", "w-2/5"]} />
      </div>
    </div>
  );
}
