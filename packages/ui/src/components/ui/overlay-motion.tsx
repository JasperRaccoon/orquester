import React from "react";

import { cn } from "../../lib/cn";
import { reducedMotion } from "../../lib/reduced-motion";

/** Run a Web Animation where there is one (jsdom has none) and motion is welcome. */
export function animate(node: Element | null, frames: Keyframe[], options: KeyframeAnimationOptions): void {
  if (!node || reducedMotion() || typeof node.animate !== "function") return;
  node.animate(frames, options);
}

/** A mark of an agent action fades in, holds, and fades out. */
export const FADE: Keyframe[] = [{ opacity: 0 }, { opacity: 1, offset: 0.12 }, { opacity: 1, offset: 0.7 }, { opacity: 0 }];

/** The bubble under a point of an agent overlay (`at` null: at its bottom) with the text or key the agent sent. */
export function BubbleMark({ at, failed, icon, text, durationMs, className }: {
  at: { x: number; y: number } | null;
  failed: boolean;
  icon: React.ReactNode;
  text: string;
  durationMs: number;
  /** The bubble's maximum width. */
  className: string;
}) {
  const root = React.useRef<HTMLDivElement | null>(null);
  React.useEffect(() => {
    animate(root.current, FADE.map((frame, index) => ({ ...frame, transform: index === 0 ? "translate(-50%, 6px)" : "translate(-50%, 0)" })), {
      duration: durationMs,
      fill: "forwards"
    });
  }, [durationMs]);
  return (
    <div
      ref={root}
      className="absolute"
      style={at ? { left: at.x, top: at.y + 14, transform: "translate(-50%, 0)" } : { left: "50%", bottom: 16, transform: "translate(-50%, 0)" }}
    >
      <span
        className={cn(
          "inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs shadow-lg ring-1",
          failed ? "bg-danger-soft text-danger ring-danger/40" : "bg-neutral-950/90 text-neutral-100 ring-accent/40",
          className
        )}
      >
        <span className={cn("shrink-0", failed ? "text-danger" : "text-accent")}>{icon}</span>
        <span className="truncate">{text}</span>
      </span>
    </div>
  );
}
