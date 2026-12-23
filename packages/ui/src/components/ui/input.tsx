import React from "react";
import { ChevronDown } from "lucide-react";
import { cn } from "../../lib/cn";

export type InputProps = React.InputHTMLAttributes<HTMLInputElement>;

/** The look every text field shares. A field with `aria-invalid` turns red by itself. */
const FIELD = cn(
  // 16px text on a phone (`max-sm:`, so a caller's own size still rules
  // above it): iOS zooms the page into any smaller field.
  "w-full min-w-0 rounded-md border border-neutral-700/80 bg-neutral-900/60 text-ui max-sm:text-base",
  "text-neutral-100 placeholder:text-neutral-500 transition-[color,background-color,border-color,box-shadow] duration-150",
  "can-hover:enabled:hover:border-neutral-600 focus:outline-none focus-visible:border-accent focus-visible:ring-[3px] focus-visible:ring-accent-solid/25",
  "aria-[invalid=true]:border-danger-500/70 aria-[invalid=true]:focus-visible:border-danger aria-[invalid=true]:focus-visible:ring-danger-500/25",
  "disabled:cursor-not-allowed disabled:opacity-50"
);

export const Input = React.forwardRef<HTMLInputElement, InputProps>(
  ({ className, ...props }, ref) => (
    <input
      ref={ref}
      className={cn(
        FIELD,
        "h-8 px-2.5",
        // Taller under a finger; the sides keep the caller's padding (a
        // `pl-8` that clears a leading icon must not lose to a touch rule).
        "coarse:h-10",
        className
      )}
      {...props}
    />
  )
);
Input.displayName = "Input";

export type TextareaProps = React.TextareaHTMLAttributes<HTMLTextAreaElement>;

/** `Input`'s look over several lines; it resizes downward only. */
export const Textarea = React.forwardRef<HTMLTextAreaElement, TextareaProps>(({ className, ...props }, ref) => (
  <textarea ref={ref} className={cn(FIELD, "block min-h-16 resize-y px-2.5 py-1.5", className)} {...props} />
));
Textarea.displayName = "Textarea";

export type SelectProps = React.SelectHTMLAttributes<HTMLSelectElement>;

/** The platform's own picker behind `Input`'s look. `className` styles the select; it fills its parent. */
export const Select = React.forwardRef<HTMLSelectElement, SelectProps>(({ className, children, ...props }, ref) => (
  <span className="relative block min-w-0">
    <select ref={ref} className={cn(FIELD, "h-8 cursor-pointer appearance-none truncate pl-2.5 pr-8 coarse:h-10", className)} {...props}>
      {children}
    </select>
    <ChevronDown size={14} aria-hidden className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-neutral-400" />
  </span>
));
Select.displayName = "Select";
