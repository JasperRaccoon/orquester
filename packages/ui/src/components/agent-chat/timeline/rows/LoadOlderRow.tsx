import React from "react";
import { ChevronsUp, LoaderCircle } from "lucide-react";

export interface LoadOlderRowProps {
  /** A `GET …/history` is in flight: the button spins and cannot be pressed again. */
  loading: boolean;
  /** Why the last load failed, in words; shown under the button, which stays to retry. */
  error: string | null;
  onLoad: () => void;
}

/**
 * "Load older turns" — the door to the indexed history above the retained
 * window (design 2026-09-23 §C "History page", "Client").
 *
 * **Not a timeline row.** It carries no `data-timeline-row-id`, so the
 * reading-anchor walk and a reveal step over it, and it is never part of the
 * row list the store projects: it sits above the first row, in the scroll
 * content, only while something older exists.
 *
 * The spinner is allowed here and nowhere else in the timeline: this control
 * has a request of its own in flight (the working row's rule — "keep the
 * spinner for a control whose own request is in flight").
 */
export const LoadOlderRow = React.memo(function LoadOlderRow({
  loading,
  error,
  onLoad
}: LoadOlderRowProps): React.ReactElement {
  return (
    <div
      data-timeline-load-older=""
      className="ac-column flex select-none flex-col items-center gap-1 pb-3"
    >
      <button
        type="button"
        data-timeline-load-older-button=""
        onClick={onLoad}
        disabled={loading}
        aria-busy={loading ? true : undefined}
        className="ac-press flex min-h-7 items-center gap-1.5 rounded-md px-2.5 text-xs font-medium text-neutral-400 transition-colors can-hover:enabled:hover:bg-neutral-900 can-hover:enabled:hover:text-neutral-100 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent disabled:cursor-default coarse:min-h-10 coarse:px-4"
      >
        {loading ? (
          <LoaderCircle size={12} strokeWidth={1.8} aria-hidden className="animate-spin" />
        ) : (
          <ChevronsUp size={12} strokeWidth={1.8} aria-hidden />
        )}
        {loading ? "Loading older turns…" : "Load older turns"}
      </button>
      {error !== null && !loading ? (
        <p role="alert" className="max-w-full select-text px-2 text-center text-xs text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : null}
    </div>
  );
});
