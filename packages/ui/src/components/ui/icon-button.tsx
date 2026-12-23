import React from "react";
import { cn } from "../../lib/cn";
import { useTooltip, type TooltipSide } from "./tooltip";

export interface IconButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
  /** The shortcut that does the same thing, shown in the tooltip. */
  shortcut?: string;
  /** Where the tooltip opens (below unless there is no room). */
  tooltipSide?: TooltipSide;
}

/**
 * Square, borderless button for icon-only affordances (toolbar, titlebar).
 * 28px for a mouse, 40px for a finger (`coarse:`); the label is its tooltip
 * and its accessible name. A `title` of its own replaces the tooltip's text
 * (why it is disabled, say), and an empty one removes the tooltip.
 */
export const IconButton = React.forwardRef<HTMLButtonElement, IconButtonProps>(
  (
    { className, label, shortcut, tooltipSide, title, onPointerEnter, onPointerLeave, onPointerDown, onFocus, onBlur, ...props },
    ref
  ) => {
    const text = title ?? label;
    const { hovered, handlers, tip } = useTooltip<HTMLButtonElement>({ label: text, shortcut, side: tooltipSide });
    // A control disabled under the pointer may never hear it leave.
    const { disabled } = props;
    const { onPointerLeave: endHover } = handlers;
    React.useEffect(() => {
      if (disabled) endHover();
    }, [disabled]);
    return (
      <>
        <button
          ref={ref}
          aria-label={label}
          // Gone under a mouse, so the browser's own tooltip never doubles this one.
          title={hovered ? undefined : text}
          onPointerEnter={(event) => {
            handlers.onPointerEnter(event);
            onPointerEnter?.(event);
          }}
          onPointerLeave={(event) => {
            handlers.onPointerLeave();
            onPointerLeave?.(event);
          }}
          onPointerDown={(event) => {
            handlers.onPointerDown();
            onPointerDown?.(event);
          }}
          onFocus={(event) => {
            handlers.onFocus(event);
            onFocus?.(event);
          }}
          onBlur={(event) => {
            handlers.onBlur();
            onBlur?.(event);
          }}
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
        {tip}
      </>
    );
  }
);
IconButton.displayName = "IconButton";
