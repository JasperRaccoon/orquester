import React from "react";
import { cn } from "../../lib/cn";

export interface ActivityPulseProps {
  /** Moving while work runs; still, the three bars rest at uneven heights. */
  active?: boolean;
  /** Bar height in px (the width follows). */
  size?: number;
  /** Its accessible name; omitted, it is decorative (the text beside it says the state). */
  label?: string;
  /** The colour is `currentColor`: pass a text colour. */
  className?: string;
}

const REST = [0.45, 0.8, 0.6];

/**
 * Three bars that move while an agent works: the app's one sign for "running
 * now", the same in a tab, the sidebar, a workflow run and the chat. Something
 * that wants the user is a dot, never this.
 */
export const ActivityPulse: React.FC<ActivityPulseProps> = ({ active = true, size = 9, label, className }) => {
  const bar = Math.max(1.5, size / 5);
  return (
    <span
      {...(label ? { role: "img", "aria-label": label, title: label } : { "aria-hidden": true })}
      className={cn("inline-flex shrink-0 items-center text-accent", className)}
      style={{ height: size, gap: bar * 0.7 }}
    >
      {REST.map((rest, index) => (
        <span
          key={index}
          className={cn("h-full rounded-full bg-current", active && "animate-beat motion-reduce:animate-none")}
          style={{
            width: bar,
            transform: `scaleY(${rest})`,
            animationDelay: active ? `${index * -370}ms` : undefined
          }}
        />
      ))}
    </span>
  );
};
