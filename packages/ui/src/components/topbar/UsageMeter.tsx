import React from "react";
import { useElementWidth } from "../../hooks/use-element-width";
import { cn } from "../../lib/cn";
import { barClass } from "./usage-format";
import type { UsagePace } from "./usage-pace";

/** A bar narrower than this (px) has no room for a readable pace tick. */
const fitsPaceTick = (width: number) => width >= 24;

/** The even-spend mark: a 2px stroke over the bar where the window's elapsed time sits. */
const PaceTick: React.FC<{ elapsed: number }> = ({ elapsed }) => {
  const [ref, fits] = useElementWidth<HTMLSpanElement, boolean>(fitsPaceTick);
  return (
    <span ref={ref} aria-hidden className="pointer-events-none absolute inset-0">
      {fits !== false && (
        <span
          className="absolute -inset-y-[3px] w-0.5 -translate-x-1/2 rounded-full bg-neutral-100 ring-2 ring-neutral-900"
          style={{ left: `clamp(1px, ${(elapsed * 100).toFixed(2)}%, calc(100% - 1px))` }}
        />
      )}
    </span>
  );
};

/** How much of a quota window is used, coloured by how close it is to its limit. */
export const UsageMeter: React.FC<{ percent: number; muted?: boolean; pace?: UsagePace | null; className?: string }> = ({
  percent,
  muted = false,
  pace = null,
  className
}) => (
  <span
    className={cn("relative block h-1.5", className)}
    title={pace ? `${Math.round(percent)}% used, ${Math.round(pace.elapsed * 100)}% of the window passed: ${pace.label}` : undefined}
  >
    <span className="block h-full overflow-hidden rounded-full bg-neutral-800">
      <span
        className={cn(
          "block h-full rounded-full transition-[width] duration-500 ease-out-expo motion-reduce:transition-none",
          muted ? "bg-neutral-600" : barClass(percent)
        )}
        // A sliver under 1% still shows: used is never drawn as untouched.
        style={{ width: percent > 0 ? `max(3px, ${Math.min(100, percent)}%)` : 0 }}
      />
    </span>
    {pace && <PaceTick elapsed={pace.elapsed} />}
  </span>
);
