import React from "react";
import { cn } from "../../lib/cn";

/** A key or chord beside the action it runs. Hidden where there is no keyboard (`coarse:`). */
export const Kbd: React.FC<{ children: React.ReactNode; className?: string }> = ({ children, className }) => (
  <kbd
    className={cn(
      "inline-flex h-[1.125rem] min-w-[1.125rem] shrink-0 items-center justify-center rounded border border-neutral-700/80 px-1 font-sans text-micro font-medium text-neutral-400 coarse:hidden",
      className
    )}
  >
    {children}
  </kbd>
);
