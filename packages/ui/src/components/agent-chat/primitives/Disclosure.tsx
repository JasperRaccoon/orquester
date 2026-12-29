import React from "react";
import { ChevronRight } from "lucide-react";

/**
 * The rotating chevron. 90° clockwise on open, 200ms — never 180°, which reads
 * as a different control rather than the same one opened.
 * *T3: apps/web/src/components/chat/MessagesTimeline.tsx:2777-2782*
 */
export function DisclosureChevron({ open }: { open: boolean }): React.ReactElement {
  return (
    <span className="flex h-4 w-4 shrink-0 items-center justify-center">
      <ChevronRight
        size={12}
        aria-hidden
        data-open={open ? "true" : "false"}
        className="ac-chevron shrink-0 text-neutral-500"
      />
    </span>
  );
}

/**
 * The animated region on its own: each row builds its own header.
 *
 * It animates `grid-template-rows: 0fr → 1fr` where T3 animates a height
 * measured in JS (`AnimatedHeight.tsx`). That nests for free and is
 * height-safe while content streams: a tool whose output grows inside an open
 * panel keeps sizing to `auto`, where a measured height would clip the new
 * lines until something re-measured.
 */
export function DisclosurePanel({
  open,
  children
}: {
  open: boolean;
  children: React.ReactNode;
}): React.ReactElement {
  return (
    <div data-open={open ? "true" : "false"} className="ac-disclosure">
      <div className="ac-disclosure-panel">{children}</div>
    </div>
  );
}
