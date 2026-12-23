import React from "react";
import { cn } from "../../lib/cn";

export type ButtonVariant = "default" | "ghost" | "outline";
export type ButtonSize = "sm" | "default" | "icon";

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
}

const VARIANTS: Record<ButtonVariant, string> = {
  // Hover must stay inside the themed scale: a literal `bg-white` reads as
  // "brighter" only on the dark palette — on a light one it inverts into a
  // near-invisible white-on-white button.
  default: "bg-neutral-200 text-neutral-900 hover:bg-neutral-50",
  ghost: "text-neutral-300 hover:bg-neutral-800 hover:text-neutral-100",
  outline: "border border-neutral-700 text-neutral-200 hover:bg-neutral-800"
};

/** Each size grows to a 40px target where the pointer is a finger (`coarse:`). */
const SIZES: Record<ButtonSize, string> = {
  default: "h-8 px-3 text-sm gap-2 coarse:h-10 coarse:px-4",
  sm: "h-7 px-2.5 text-xs gap-1.5 coarse:h-10 coarse:px-3.5",
  icon: "h-7 w-7 coarse:h-10 coarse:w-10"
};

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant = "default", size = "default", ...props }, ref) => (
    <button
      ref={ref}
      className={cn(
        "inline-flex select-none items-center justify-center rounded-md font-medium",
        "transition-[color,background-color,border-color,opacity,transform] duration-150 ease-out",
        // Press feedback that works on any caller's colours (a danger button's too).
        "active:scale-[0.98] active:opacity-90 motion-reduce:active:scale-100",
        "focus:outline-none focus-visible:ring-2 focus-visible:ring-neutral-500",
        "disabled:pointer-events-none disabled:opacity-50",
        VARIANTS[variant],
        SIZES[size],
        className
      )}
      {...props}
    />
  )
);
Button.displayName = "Button";
