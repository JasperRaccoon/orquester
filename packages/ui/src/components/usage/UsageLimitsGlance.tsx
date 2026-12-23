import React, { useMemo } from "react";
import { ChevronRight } from "lucide-react";
import { usageAgentEnabled } from "@orquester/config";

import { useUsageNow } from "../../hooks";
import { cn } from "../../lib/cn";
import { useAppStore } from "../../store/app";
import { barClass, formatCountdown, labelForAgent } from "../topbar/usage-format";
import { formatMinutes, limitRows, type LimitRow } from "./usage-limits.logic";

/** Beyond these the rest is one step away, in the Limits tab. */
const SHOWN = 4;

function outlookText(row: LimitRow, now: number): string {
  const reset = formatCountdown(row.resetsAt, now).replace(/\.$/, "");
  if (row.outlook === "running-out") return `Full in about ${formatMinutes(row.fullInMins ?? 0)} at this pace`;
  if (row.outlook === "reached") return reset ? `Limit reached. ${reset}` : "Limit reached";
  if (row.stale) return "Last known reading";
  return reset;
}

/**
 * The quota windows closest to stopping work, beside the usage that fills them. It reads the
 * snapshot the app already keeps and asks for nothing; no reading shows nothing.
 */
export const UsageLimitsGlance: React.FC<{ hiddenAgents: readonly string[]; onOpen: () => void; className?: string }> = ({
  hiddenAgents,
  onOpen,
  className
}) => {
  const usage = useAppStore((s) => s.usage);
  const prefs = useAppStore((s) => s.appConfig.usage);
  const now = useUsageNow();
  const rows = useMemo(
    () => limitRows((usage?.agents ?? []).filter((a) => usageAgentEnabled(prefs, a.id) && !hiddenAgents.includes(a.id)), now),
    [usage, prefs, hiddenAgents, now]
  );
  if (rows.length === 0) return null;
  const trouble = rows.filter((r) => r.outlook !== "fine").length;
  return (
    <section aria-label="Limits" className={cn("flex min-w-0 flex-col gap-3", className)}>
      <button
        type="button"
        onClick={onOpen}
        className="group -mx-2 flex h-7 items-center gap-1.5 rounded-md px-2 text-left text-sm font-medium text-neutral-100 transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent can-hover:hover:bg-neutral-800/60 coarse:h-10"
      >
        Limits
        <span className={cn("min-w-0 flex-1 truncate text-xs font-normal", trouble > 0 ? "text-warn" : "text-neutral-400")}>
          {trouble > 0 ? (trouble === 1 ? "1 needs care" : `${trouble} need care`) : "All on track"}
        </span>
        <ChevronRight size={14} aria-hidden className="shrink-0 text-neutral-500 transition-transform duration-150 can-hover:group-hover:translate-x-0.5 motion-reduce:transition-none" />
      </button>
      <ul className="grid grid-cols-1 gap-x-8 gap-y-4 sm:max-lg:grid-cols-2">
        {rows.slice(0, SHOWN).map((row) => (
          <li key={row.key} className="flex min-w-0 flex-col gap-1.5">
            <div className="flex items-baseline justify-between gap-3 text-ui">
              <span className="min-w-0 truncate text-neutral-200">
                {labelForAgent(row.agent)} <span className="text-neutral-400">{row.window}</span>
              </span>
              <span className={cn("shrink-0 font-medium tabular-nums", row.stale ? "text-neutral-400" : "text-neutral-50")}>
                {Math.round(row.percent)}%
              </span>
            </div>
            <div
              className="relative h-1.5 rounded-full bg-neutral-800"
              title={row.elapsed === null ? undefined : `${Math.round(row.elapsed * 100)}% of the window has passed (the mark)`}
            >
              <div
                className={cn(
                  "h-full rounded-full transition-[width] duration-500 ease-out-expo motion-reduce:transition-none",
                  row.stale ? "bg-neutral-600" : barClass(row.percent)
                )}
                style={{ width: `${Math.max(0, Math.min(100, row.percent))}%` }}
              />
              {row.elapsed !== null && (
                <span
                  aria-hidden
                  className="absolute -inset-y-0.5 w-0.5 -translate-x-1/2 rounded-full bg-neutral-200 ring-2 ring-neutral-950"
                  style={{ left: `clamp(1px, ${(row.elapsed * 100).toFixed(1)}%, calc(100% - 1px))` }}
                />
              )}
            </div>
            <span
              className={cn(
                "text-xs tabular-nums",
                row.outlook === "reached" ? "text-danger" : row.outlook === "running-out" ? "text-warn" : "text-neutral-500"
              )}
            >
              {outlookText(row, now)}
            </span>
          </li>
        ))}
      </ul>
      {rows.length > SHOWN && <p className="text-xs text-neutral-500">{rows.length - SHOWN} more in Limits</p>}
    </section>
  );
};
