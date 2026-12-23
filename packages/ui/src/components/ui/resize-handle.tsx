import React from "react";
import { cn } from "../../lib/cn";
import {
  useResizeDrag,
  type ResizeOrientation,
  type UseResizeDragOptions
} from "../../hooks/use-resize-drag";

export interface ResizeHandleProps extends UseResizeDragOptions {
  /**
   * Extra classes on the root. Use this for placement — e.g. a grid-view
   * divider passes absolute-positioning classes/`style` so the handle overlays
   * a track boundary; inline seams need nothing (the root sits in flow as a 1px
   * column/row and the hit area straddles it without affecting layout).
   */
  className?: string;
  style?: React.CSSProperties;
  "aria-label"?: string;
}

/**
 * A draggable divider: nothing at rest but the gap between two panes, a grip in
 * the middle of that gap under a pointer, and a longer accent one while it
 * moves. Under a finger, which cannot hover, the grip is always there, quietly.
 * A wider invisible hit area straddles the seam. The hit area is
 * absolutely positioned so it never affects layout, carries `touch-action:none`
 * (Pointer Events own the gesture) and `app-no-drag` (inert on web; protects the
 * Electron titlebar drag band), and exposes `role="separator"` +
 * `aria-orientation`. Double-click resets via `onReset`.
 *
 * Wraps {@link useResizeDrag} entirely, so seam components pass only sizing
 * props (`getCurrent`/`onResize`/`onCommit`/clamp) and never touch the hook.
 */
export const ResizeHandle: React.FC<ResizeHandleProps> = ({
  className,
  style,
  "aria-label": ariaLabel,
  ...dragOpts
}) => {
  const orientation: ResizeOrientation = dragOpts.orientation;
  const vertical = orientation === "vertical";
  const { dragging, handlers } = useResizeDrag(dragOpts);

  return (
    <div
      className={cn("group relative shrink-0", vertical ? "w-0 self-stretch" : "h-0 w-full", className)}
      style={style}
    >
      {/* The root has ZERO in-flow footprint (w-0/h-0), so the grip never adds
          a pixel beside its pane. A pointer passing over does not light it. */}
      <span
        aria-hidden
        className={cn(
          "pointer-events-none absolute z-10 rounded-full transition-[height,width,background-color,opacity] duration-200 ease-out-expo motion-reduce:transition-none",
          vertical ? "left-0 top-1/2 w-1 -translate-x-1/2 -translate-y-1/2" : "left-1/2 top-0 h-1 -translate-x-1/2 -translate-y-1/2",
          dragging
            ? cn("bg-accent", vertical ? "h-16" : "w-16")
            : cn(
                "bg-neutral-500 opacity-0 can-hover:group-hover:opacity-100 can-hover:group-hover:delay-75",
                vertical ? "h-9 can-hover:group-hover:h-12" : "w-9 can-hover:group-hover:w-12",
                !dragOpts.disabled && "coarse:opacity-50"
              )
        )}
      />
      {/* Wider invisible hit target straddling the seam; layout-neutral. */}
      <div
        role="separator"
        aria-orientation={orientation}
        aria-label={ariaLabel}
        className={cn(
          "app-no-drag absolute z-10",
          vertical
            ? "inset-y-0 left-1/2 w-3 -translate-x-1/2 cursor-col-resize coarse:w-4"
            : "inset-x-0 top-1/2 h-3 -translate-y-1/2 cursor-row-resize coarse:h-4",
          dragOpts.disabled && "pointer-events-none"
        )}
        style={{ touchAction: "none" }}
        {...handlers}
      />
    </div>
  );
};
