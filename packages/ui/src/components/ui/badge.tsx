import React from "react";
import { cn } from "../../lib/cn";

export type BadgeTone = "neutral" | "accent" | "ok" | "warn" | "danger" | "info";

const TONES: Record<BadgeTone, string> = {
  neutral: "bg-neutral-800 text-neutral-300",
  accent: "bg-accent-solid/20 text-accent",
  ok: "bg-ok-soft/50 text-ok",
  warn: "bg-warn-soft/50 text-warn",
  danger: "bg-danger-soft/50 text-danger",
  info: "bg-info-soft/50 text-info"
};

export interface BadgeProps extends React.HTMLAttributes<HTMLSpanElement> {
  tone?: BadgeTone;
  /** A small glyph before the text (10–11px). */
  icon?: React.ReactNode;
}

/** A short state or count beside a name. One or two words in sentence case, never a sentence. */
export const Badge: React.FC<BadgeProps> = ({ tone = "neutral", icon, className, children, ...props }) => (
  <span
    className={cn(
      "inline-flex h-[1.125rem] min-w-[1.125rem] shrink-0 items-center justify-center gap-1 rounded px-1.5 text-micro font-medium tabular-nums",
      TONES[tone],
      className
    )}
    {...props}
  >
    {icon}
    {children}
  </span>
);
