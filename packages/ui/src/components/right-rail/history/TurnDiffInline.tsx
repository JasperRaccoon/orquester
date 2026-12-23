import React from "react";
import { ChevronLeft } from "lucide-react";

import { cn } from "../../../lib/cn";
import { TurnDiffBody, turnDiffTitle, type TurnDiffRequest } from "../../agent-chat/TurnDiffModal";

/**
 * A turn's diff INSIDE the panel — a phone's way to show it. The
 * app's modal layer (z-100) sits below the bottom sheet (z-110), so a modal
 * opened from inside the sheet would open behind it; the sheet shows the diff
 * in place instead. It is laid OVER the list, which stays mounted and
 * scrolled where it was, so Back returns to the same place. Same read and
 * same body as `TurnDiffModal`.
 *
 * The keyboard lands on Back, and Escape is Back — stopped here, so it never
 * reaches the sheet, which would close altogether.
 */
export function TurnDiffInline({
  request,
  onBack,
  className
}: {
  request: TurnDiffRequest;
  onBack: () => void;
  className?: string;
}): React.ReactElement {
  const backRef = React.useRef<HTMLButtonElement>(null);
  React.useEffect(() => {
    backRef.current?.focus({ preventScroll: true });
  }, [request]);
  return (
    <div
      className={cn("flex min-h-0 flex-1 flex-col", className)}
      data-history-diff=""
      role="region"
      aria-label={turnDiffTitle(request)}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented) {
          event.preventDefault();
          event.stopPropagation();
          onBack();
        }
      }}
    >
      <div className="flex h-10 shrink-0 items-center gap-1 border-b border-neutral-800 px-2 coarse:h-12">
        <button
          ref={backRef}
          type="button"
          onClick={onBack}
          className="inline-flex h-7 shrink-0 items-center gap-1 rounded-md px-1.5 text-xs text-neutral-300 hover:bg-neutral-800 hover:text-neutral-100 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:px-3"
        >
          <ChevronLeft size={14} aria-hidden />
          Back
        </button>
        <span title={turnDiffTitle(request)} className="min-w-0 truncate text-sm font-medium text-neutral-100">
          {turnDiffTitle(request)}
        </span>
      </div>
      <div className="flex min-h-0 flex-1 flex-col">
        <TurnDiffBody request={request} />
      </div>
    </div>
  );
}
