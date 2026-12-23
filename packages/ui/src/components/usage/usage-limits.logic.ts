// "Will I hit a limit?": every quota window of the reporting agents as one ranked list, each
// with what it is heading for if use goes on as it has since the window opened.

import type { AgentUsage } from "@orquester/api";

import { normalizeUsageWindows } from "../topbar/usage-format";
import { usagePace } from "../topbar/usage-pace";

/** Used up; full before it resets at this pace; or fine. */
export type LimitOutlook = "reached" | "running-out" | "fine";

export interface LimitRow {
  key: string;
  agent: string;
  /** The window's compact name: "5h", "Week", a model's name. */
  window: string;
  percent: number;
  resetsAt?: string;
  /** Share of the window's time that has passed (0–1); null when unknown. */
  elapsed: number | null;
  outlook: LimitOutlook;
  /** Running out: minutes until it is full at this pace. */
  fullInMins?: number;
  /** An old reading: shown, never projected. */
  stale: boolean;
}

/** Too little used, or too early in the window, to say anything about its end. */
const MIN_PERCENT = 10;
const MIN_ELAPSED = 0.05;

const RANK: Record<LimitOutlook, number> = { reached: 0, "running-out": 1, fine: 2 };

/** The windows of `agents`, the ones that will stop work first on top. */
export function limitRows(agents: readonly AgentUsage[], now: number): LimitRow[] {
  const rows: LimitRow[] = [];
  for (const agent of agents) {
    if (!agent.available) continue;
    const stale = agent.stale || Boolean(agent.lastKnown);
    for (const w of normalizeUsageWindows(agent.id, agent.lastKnown ?? agent)) {
      const pace = stale ? null : usagePace(w, now);
      const row: LimitRow = {
        key: `${agent.id}:${w.id}`,
        agent: agent.id,
        window: w.label,
        percent: w.percent,
        resetsAt: w.resetsAt,
        elapsed: pace?.elapsed ?? null,
        outlook: w.percent >= 100 ? "reached" : "fine",
        stale
      };
      // "Ahead" is the Limits tab's own word for it: the two never disagree over a point or two.
      if (pace?.status === "ahead" && w.durationMins && row.outlook === "fine" && w.percent >= MIN_PERCENT && pace.elapsed >= MIN_ELAPSED) {
        const passed = pace.elapsed * w.durationMins;
        const fullInMins = (passed * (100 - w.percent)) / w.percent;
        if (fullInMins < w.durationMins - passed) {
          row.outlook = "running-out";
          row.fullInMins = fullInMins;
        }
      }
      rows.push(row);
    }
  }
  return rows.sort((a, b) => RANK[a.outlook] - RANK[b.outlook] || b.percent - a.percent || a.key.localeCompare(b.key));
}

/** 95 → "1h 35m", 3000 → "2d 2h": how long until a window is full. */
export function formatMinutes(mins: number): string {
  const total = Math.max(1, Math.round(mins));
  const days = Math.floor(total / 1440);
  const hours = Math.floor((total % 1440) / 60);
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  const minutes = total % 60;
  if (hours > 0) return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  return `${minutes}m`;
}
