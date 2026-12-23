import React from "react";
import { SquareArrowRight, SquareDot, SquareMinus, SquarePlus, TriangleAlert, type LucideIcon } from "lucide-react";
import type { GitFileStatus } from "@orquester/api";
import { cn } from "../../lib/cn";

/**
 * How each status reads. The colours are five CATEGORIES, not five severities
 * (collapsing them onto danger/warn/ok/info would make "modified" and
 * "conflicted" the same colour), so they are their own per-mode variables:
 * `--git-*` in styles/globals.css, the `--diff-*` precedent.
 */
const MARKS: Record<GitFileStatus, { icon: LucideIcon; color: string; label: string }> = {
  modified: { icon: SquareDot, color: "text-[color:var(--git-modified)]", label: "Modified" },
  added: { icon: SquarePlus, color: "text-[color:var(--git-added)]", label: "Added" },
  deleted: { icon: SquareMinus, color: "text-[color:var(--git-deleted)]", label: "Deleted" },
  renamed: { icon: SquareArrowRight, color: "text-[color:var(--git-renamed)]", label: "Renamed" },
  copied: { icon: SquareArrowRight, color: "text-[color:var(--git-renamed)]", label: "Copied" },
  typechange: { icon: SquareDot, color: "text-[color:var(--git-modified)]", label: "Type changed" },
  untracked: { icon: SquarePlus, color: "text-[color:var(--git-added)]", label: "New, not tracked yet" },
  conflicted: { icon: TriangleAlert, color: "text-[color:var(--git-conflict)]", label: "Has conflicts" }
};

/** What git says happened to a file: a shape and a colour, named for a pointer and a screen reader. */
export const StatusMark: React.FC<{ status: GitFileStatus; size?: number; className?: string }> = ({
  status,
  size = 14,
  className
}) => {
  const { icon: Icon, color, label } = MARKS[status];
  return (
    <span role="img" aria-label={label} title={label} className={cn("inline-flex shrink-0", color, className)}>
      <Icon size={size} strokeWidth={1.9} aria-hidden />
    </span>
  );
};

/** Lines added and removed. Nothing for a side with none. */
export const LineCounts: React.FC<{ additions: number; deletions: number; className?: string }> = ({
  additions,
  deletions,
  className
}) => (
  <span className={cn("inline-flex shrink-0 gap-1.5 text-micro font-medium tabular-nums", className)}>
    {additions > 0 && <span className="text-[color:var(--git-added)]">+{additions.toLocaleString()}</span>}
    {deletions > 0 && <span className="text-[color:var(--git-deleted)]">−{deletions.toLocaleString()}</span>}
  </span>
);
