import React from "react";
import { cn } from "../../lib/cn";

export type ButtonVariant = "default" | "secondary" | "ghost" | "outline" | "danger";
export type ButtonSize = "sm" | "default" | "icon";

export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
}

const VARIANTS: Record<ButtonVariant, string> = {
  // The one primary action of a view. Everything beside it is `secondary`,
  // `outline` or `ghost`: two filled accents side by side say nothing.
  default: "bg-accent-solid text-accent-ink shadow-sm can-hover:hover:bg-accent-solid-hover",
  secondary: "bg-neutral-800 text-neutral-100 can-hover:hover:bg-neutral-700",
  ghost: "text-neutral-300 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
  outline: "border border-neutral-700 text-neutral-200 can-hover:hover:border-neutral-600 can-hover:hover:bg-neutral-800/60",
  danger: "bg-danger-600 text-white shadow-sm can-hover:hover:bg-danger-600/85"
};

/** Each size grows to a 40px target where the pointer is a finger (`coarse:`). */
const SIZES: Record<ButtonSize, string> = {
  default: "h-8 px-3 text-ui gap-2 coarse:h-10 coarse:px-4",
  sm: "h-7 px-2.5 text-xs gap-1.5 coarse:h-10 coarse:px-3.5 coarse:text-ui",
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
        // An outline, not a ring: its gap shows whatever surface the button is on.
        "focus:outline-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent",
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
