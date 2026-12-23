import React from "react";
import { cn } from "../../lib/cn";

export interface IconButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
}

/**
 * Square, borderless button for icon-only affordances (toolbar, titlebar).
 * 28px for a mouse, 40px for a finger (`coarse:`); the label is its tooltip
 * and its accessible name.
 */
export const IconButton = React.forwardRef<HTMLButtonElement, IconButtonProps>(
  ({ className, label, ...props }, ref) => (
    <button
      ref={ref}
      aria-label={label}
      title={label}
      className={cn(
        "inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-neutral-400",
        "coarse:h-10 coarse:w-10",
        // Hover only where a pointer can hover: on a touch screen a tapped
        // button would stay lit after the finger left (sticky hover); the
        // press itself shows through `active:`.
        "transition-[color,background-color,transform] duration-150 enabled:active:scale-95 motion-reduce:enabled:active:scale-100 can-hover:enabled:hover:bg-neutral-800 can-hover:enabled:hover:text-neutral-100 enabled:active:bg-neutral-700",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
        "disabled:cursor-not-allowed disabled:opacity-40",
        className
      )}
      {...props}
    />
  )
);
IconButton.displayName = "IconButton";
