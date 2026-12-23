import React from "react";
import { cn } from "../../lib/cn";

export type InputProps = React.InputHTMLAttributes<HTMLInputElement>;

export const Input = React.forwardRef<HTMLInputElement, InputProps>(
  ({ className, ...props }, ref) => (
    <input
      ref={ref}
      className={cn(
        // 16px text on a phone (`max-sm:`, so a caller's own size still rules
        // above it): iOS zooms the page into any smaller field.
        "h-8 w-full min-w-0 rounded-md border border-neutral-700/80 bg-neutral-900/60 px-2.5 text-ui max-sm:text-base",
        // Taller under a finger; the sides keep the caller's padding (a
        // `pl-8` that clears a leading icon must not lose to a touch rule).
        "coarse:h-10",
        "text-neutral-100 placeholder:text-neutral-500 transition-[color,background-color,border-color,box-shadow] duration-150",
        "can-hover:enabled:hover:border-neutral-600 focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25",
        "disabled:cursor-not-allowed disabled:opacity-50",
        className
      )}
      {...props}
    />
  )
);
Input.displayName = "Input";
