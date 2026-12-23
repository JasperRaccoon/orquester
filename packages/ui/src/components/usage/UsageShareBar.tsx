import React from "react";

import type { UsageTokenTotals } from "@orquester/api";

import { cn } from "../../lib/cn";
import { formatPercent, formatUsd } from "../../lib/usage-history-format";
import type { UsageCostBySpeed, UsageCostByType } from "./usage-view.logic";

/** A premium under half a cent is rounding noise. */
const PREMIUM_MIN = 0.005;

export interface ShareSegment {
  label: string;
  value: number;
  color: string;
}

/**
 * Monochrome ink: the foreground mixed into the page at `percent`. Types and speeds stay
 * grey so hue is left to the agents, and the neutral scale flips with the mode.
 */
const ink = (percent: number) => `color-mix(in oklab, rgb(var(--n-50)) ${percent}%, rgb(var(--n-950)))`;

export const TYPE_COLORS = { input: ink(62), cacheRead: ink(28), cacheWrite: ink(76), output: ink(100), other: ink(45) };

export function tokenTypeSegments(t: UsageTokenTotals): ShareSegment[] {
  return [
    { label: "Input", value: t.input, color: TYPE_COLORS.input },
    { label: "Cache read", value: t.cacheRead, color: TYPE_COLORS.cacheRead },
    { label: "Cache write", value: t.cacheWrite, color: TYPE_COLORS.cacheWrite },
    { label: "Output", value: t.output, color: TYPE_COLORS.output }
  ];
}

export function costTypeSegments(c: UsageCostByType): ShareSegment[] {
  return [
    { label: "Input", value: c.input, color: TYPE_COLORS.input },
    { label: "Cache read", value: c.cacheRead, color: TYPE_COLORS.cacheRead },
    { label: "Cache write", value: c.cacheWrite, color: TYPE_COLORS.cacheWrite },
    { label: "Output", value: c.output, color: TYPE_COLORS.output },
    { label: "Other", value: c.other, color: TYPE_COLORS.other }
  ];
}

export function speedCostSegments(c: UsageCostBySpeed): ShareSegment[] {
  return [
    { label: "Standard", value: c.standard, color: ink(34) },
    { label: "Fast", value: c.fast, color: ink(68) },
    { label: "Ultrafast", value: c.ultrafast, color: ink(100) }
  ];
}

/** "Cost by speed"'s aside: what fast/ultrafast cost over standard rates, when anything. */
export function speedPremiumAside(premiumUsd: number): React.ReactNode {
  if (!(premiumUsd >= PREMIUM_MIN)) return undefined;
  return (
    <span className="text-xs tabular-nums text-neutral-500" title="What these requests cost over the same tokens at standard rates">
      Premium {formatUsd(premiumUsd)}
    </span>
  );
}

/** One whole split into its parts, 8px tall: the figures are in the text beside it. Nothing when it is all zero. */
export const ProportionBar: React.FC<{
  label: string;
  segments: readonly ShareSegment[];
  format: (value: number) => string;
  className?: string;
}> = ({ label, segments, format, className }) => {
  const visible = segments.filter((s) => s.value > 0);
  const total = visible.reduce((sum, s) => sum + s.value, 0);
  if (total <= 0) return null;
  return (
    <div
      role="img"
      aria-label={`${label}: ${visible.map((s) => `${s.label} ${format(s.value)}`).join(", ")}`}
      className={cn("flex h-2 min-w-0 gap-0.5", className)}
    >
      {visible.map((s) => (
        <div
          key={s.label}
          title={`${s.label} · ${format(s.value)} · ${formatPercent(s.value / total)}`}
          className="h-full min-w-1 rounded-[2px] transition-[flex-grow] duration-300 ease-out-expo first:rounded-l-full last:rounded-r-full motion-reduce:transition-none"
          style={{ flexGrow: s.value / total, flexShrink: 1, flexBasis: 0, backgroundColor: s.color }}
        />
      ))}
    </div>
  );
};

/** A labelled proportion bar with a legend; nothing when every segment is zero. */
export const UsageShareBar: React.FC<{
  label: string;
  segments: readonly ShareSegment[];
  format: (value: number) => string;
  aside?: React.ReactNode;
}> = ({ label, segments, format, aside }) => {
  const visible = segments.filter((s) => s.value > 0);
  const total = visible.reduce((sum, s) => sum + s.value, 0);
  if (total <= 0) return null;
  return (
    <div className="flex min-w-0 flex-col gap-2.5">
      <div className="flex items-baseline justify-between gap-3">
        <h3 className="text-sm font-medium text-neutral-100">{label}</h3>
        {aside}
      </div>
      <ProportionBar label={label} segments={visible} format={format} />
      <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
        {visible.map((s) => (
          <span key={s.label} className="inline-flex items-center gap-1.5">
            <span aria-hidden className="h-2 w-2 shrink-0 rounded-[2px]" style={{ backgroundColor: s.color }} />
            <span className="text-neutral-400">{s.label}</span>
            <span className="tabular-nums text-neutral-200">{format(s.value)}</span>
          </span>
        ))}
      </div>
    </div>
  );
};
