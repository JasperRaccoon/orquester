import React from "react";
import { cn } from "../../lib/cn";

/** One grey block in the shape of what is loading. Put `aria-busy` on the region, not here. */
export const Skeleton: React.FC<{ className?: string }> = ({ className }) => (
  <span aria-hidden className={cn("block h-3 rounded bg-neutral-800/80", className)} />
);

const WIDTHS = ["w-3/5", "w-2/5", "w-1/2", "w-1/3", "w-2/3"];

/** A list of rows on its way: the shape of the rows, not a spinner. */
export const SkeletonRows: React.FC<{ rows?: number; icon?: boolean; label?: string; className?: string }> = ({
  rows = 4,
  icon = true,
  label = "Loading",
  className
}) => (
  <div role="status" aria-label={label} className={cn("flex animate-pulse flex-col gap-1 motion-reduce:animate-none", className)}>
    {Array.from({ length: rows }, (_, index) => (
      <div key={index} className="flex h-10 items-center gap-3 px-2">
        {icon && <Skeleton className="h-6 w-6 shrink-0 rounded-md" />}
        <Skeleton className={WIDTHS[index % WIDTHS.length]} />
      </div>
    ))}
  </div>
);
