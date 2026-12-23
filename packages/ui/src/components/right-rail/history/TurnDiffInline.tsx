import React from "react";
import { ArrowLeft } from "lucide-react";

import { cn } from "../../../lib/cn";
import { IconButton } from "../../ui/icon-button";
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
      <div className="flex h-10 shrink-0 items-center gap-1.5 px-2 coarse:h-12">
        <IconButton ref={backRef} label="Back to the history" onClick={onBack}>
          <ArrowLeft size={15} aria-hidden />
        </IconButton>
        <h3 title={turnDiffTitle(request)} className="min-w-0 truncate text-ui font-semibold text-neutral-100">
          {turnDiffTitle(request)}
        </h3>
      </div>
      <div className="flex min-h-0 flex-1 flex-col">
        <TurnDiffBody request={request} />
      </div>
    </div>
  );
}
