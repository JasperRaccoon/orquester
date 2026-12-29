import React from "react";
import { Gauge, TrendingDown, TrendingUp } from "lucide-react";
import { cn } from "../../lib/cn";
import type { AgentUsage } from "@orquester/api";
import type { UsageResetFormat } from "../../lib/usage-display";
import { LoginExpiryWarning } from "../auth/LoginExpiryWarning";
import type { LoginStatus } from "../../lib/login-expiry";
import { relativeTime } from "../../lib/relative-time";
import { formatReset, formatUsageCapacity, normalizeUsageWindows, type NormalizedUsageWindow } from "./usage-format";
import { usagePace, type UsagePaceStatus } from "./usage-pace";
import { UsageMeter } from "./UsageMeter";

/** Side-by-side columns per window count, from `sm` up (stacked below); four or more windows wrap at three. */
const GRID_COLS: Record<number, string> = { 2: "sm:grid-cols-2", 3: "sm:grid-cols-3" };

/** The most windows any one card of this agent lays side by side (1–3). */
export function maxWindowCount(agent: AgentUsage): number {
  const sources = [agent, ...(agent.accounts ?? []), ...(agent.system ? [agent.system] : [])];
  return Math.max(1, ...sources.map((s) => Math.min(3, normalizeUsageWindows(agent.id, s.lastKnown ?? s).length)));
}

const PACE_ICON: Record<UsagePaceStatus, typeof Gauge> = { ahead: TrendingUp, on: Gauge, under: TrendingDown };

/** One window: its name and share on one line, the bar under it, then when it resets and how fast it goes. */
const WindowCell: React.FC<{
  window: NormalizedUsageWindow;
  long: boolean;
  muted: boolean;
  resetFormat: UsageResetFormat;
  now: number;
  historical?: boolean;
  showPace?: boolean;
}> = ({ window, long, muted, resetFormat, now, historical, showPace }) => {
  // A muted or last-known reading is old or empty: its pace against the clock would be fiction.
  const pace = showPace && !muted && !historical ? usagePace(window, now) : null;
  const PaceIcon = pace ? PACE_ICON[pace.status] : null;
  const label = long ? (historical && window.id === "weekly" ? "Weekly" : window.longLabel) : window.label;
  const capacity = formatUsageCapacity(window);
  const reset = historical && window.resetsAt && Date.parse(window.resetsAt) <= now
    ? `Reset ${new Date(window.resetsAt).toLocaleString()}`
    : formatReset(window.resetsAt, resetFormat, now);
  return (
    <div className="min-w-0">
      <div className="flex items-baseline justify-between gap-2">
        <span className="min-w-0 truncate text-ui text-neutral-300" title={label}>{label}</span>
        <span className={cn("shrink-0 text-sm font-medium tabular-nums", muted ? "text-neutral-500" : "text-neutral-50")}>
          {Math.round(window.percent)}%
        </span>
      </div>
      <UsageMeter percent={window.percent} muted={muted} pace={pace} className="mt-2" />
      {/* Omitted rather than rendered empty — a window with no absolute numbers
          and no reset time must not leave a gap under its bar. */}
      {(capacity || reset || pace) && (
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs tabular-nums text-neutral-400">
          {capacity && <span className="basis-full truncate">{capacity}</span>}
          {reset && <span className="min-w-0">{reset}</span>}
          {pace && PaceIcon && (
            <span className={cn("inline-flex items-center gap-1", pace.status === "ahead" ? "text-warn" : "text-neutral-500")}>
              <PaceIcon size={12} className="shrink-0" aria-hidden />
              {pace.label}
            </span>
          )}
        </div>
      )}
    </div>
  );
};

/** A row of windows side by side. */
export const UsageWindowGrid: React.FC<{
  windows: NormalizedUsageWindow[];
  muted: boolean;
  resetFormat: UsageResetFormat;
  now: number;
  /** Spelled-out labels ("Session (5h)") instead of the compact "5h". */
  long?: boolean;
  historical?: boolean;
  /** Mark each bar's even-spend position and label the pace (the Usage view's Limits tab). */
  showPace?: boolean;
}> = ({ windows, muted, resetFormat, now, long = false, historical, showPace }) => (
  <div
    className={cn(
      "grid grid-cols-1 gap-x-6 gap-y-4",
      GRID_COLS[Math.min(windows.length, 3)]
    )}
  >
    {windows.map((w) => (
      <WindowCell
        key={w.id}
        window={w}
        long={long}
        muted={muted}
        resetFormat={resetFormat}
        now={now}
        historical={historical}
        showPace={showPace}
      />
    ))}
  </div>
);

/**
 * One login's quota card in Settings → Usage and the Usage view's Limits tab:
 * name and plan, then its windows side by side. `name` is optional so a pooled
 * agent without per-account rows uses the same chrome.
 */
export const UsageAccountCard: React.FC<{
  name?: React.ReactNode;
  /** Right side of the name row: plan, Stale badge. */
  meta?: React.ReactNode;
  windows: NormalizedUsageWindow[];
  muted: boolean;
  resetFormat: UsageResetFormat;
  now: number;
  long?: boolean;
  login?: LoginStatus;
  lastKnown?: boolean;
  asOf?: string;
  showPace?: boolean;
}> = ({ name, meta, windows, muted, resetFormat, now, long, login, lastKnown, asOf, showPace }) => (
  <div className="rounded-lg bg-neutral-800/40 px-4 py-3">
    {name != null && (
      <div className="mb-3 flex min-h-5 items-center justify-between gap-2">
        <p className="min-w-0 truncate text-sm font-medium text-neutral-50">{name}</p>
        {meta && <div className="flex shrink-0 items-center gap-1">{meta}</div>}
      </div>
    )}
    {login && <LoginExpiryWarning login={login} now={now} className="mb-2" />}
    {lastKnown && windows.length > 0 && (
      <p className="mb-2 text-xs text-warn" title={asOf ? new Date(asOf).toLocaleString() : undefined}>
        Last known usage{asOf ? ` · ${relativeTime(asOf, now)}` : ""}
      </p>
    )}
    {windows.length > 0 ? (
      <UsageWindowGrid
        windows={windows}
        muted={muted}
        resetFormat={resetFormat}
        now={now}
        long={long}
        historical={lastKnown}
        showPace={showPace}
      />
    ) : (
      <p className="text-xs text-neutral-500">No reading yet.</p>
    )}
  </div>
);
