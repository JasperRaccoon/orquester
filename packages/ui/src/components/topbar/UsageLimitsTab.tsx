import React from "react";
import { TrendingUp } from "lucide-react";
import type { AgentUsage, UsageAccount } from "@orquester/api";
import { Badge } from "../ui";
import { getRegistryIcon } from "../../icons";
import { useUsageNow, useUsageResetFormat } from "../../hooks";
import { shortAccountLabel } from "../../lib/account-label";
import type { UsageResetFormat } from "../../lib/usage-display";
import { cn } from "../../lib/cn";
import { relativeTime } from "../../lib/relative-time";
import { LoginExpiryWarning } from "../auth/LoginExpiryWarning";
import { UsageMeter } from "./UsageMeter";
import {
  formatReset,
  formatUsageCapacity,
  labelForAgent,
  minutesSince,
  normalizeUsageWindows,
  RESET_HEADING,
  resetCell,
  STALE_MIN,
  usageLoginHint,
  type NormalizedUsageWindow
} from "./usage-format";
import { usagePace } from "./usage-pace";

/** Window · bar · used · reset, the same columns for every login, so a number is found by eye. */
const COLUMNS: Record<UsageResetFormat, string> = {
  relative: "grid-cols-[4rem_minmax(0,1fr)_3.25rem_4.25rem]",
  absolute: "grid-cols-[4rem_minmax(0,1fr)_3.25rem_6rem]",
  both: "grid-cols-[4rem_minmax(0,1fr)_3.25rem_10rem] max-sm:grid-cols-[3rem_minmax(0,1fr)_3rem_9.5rem]"
};
const ROW = "grid items-center gap-x-2.5";

const WindowRow: React.FC<{
  window: NormalizedUsageWindow;
  /** An old or replaced reading: grey, and no pace against a clock it no longer follows. */
  muted: boolean;
  /** The last known reading of a login that no longer answers. */
  historical: boolean;
  format: UsageResetFormat;
  now: number;
}> = ({ window, muted, historical, format, now }) => {
  const pace = muted || historical ? null : usagePace(window, now);
  const capacity = formatUsageCapacity(window);
  return (
    <>
      <div role="row" className={cn(ROW, COLUMNS[format], "h-6")}>
        <span role="rowheader" className="truncate text-ui text-neutral-400" title={window.longLabel}>
          {window.label}
        </span>
        <span role="cell">
          <UsageMeter percent={window.percent} muted={muted} pace={pace} />
        </span>
        <span
          role="cell"
          className={cn("flex items-center justify-end gap-1 text-ui font-medium tabular-nums", muted ? "text-neutral-500" : "text-neutral-50")}
        >
          {pace?.status === "ahead" && (
            <span role="img" aria-label={pace.label} title="Being used faster than the window passes" className="text-warn">
              <TrendingUp size={12} aria-hidden />
            </span>
          )}
          {Math.round(window.percent)}%
        </span>
        <span
          role="cell"
          className="truncate text-right text-xs tabular-nums text-neutral-400"
          title={formatReset(window.resetsAt, "both", now) || undefined}
        >
          {resetCell(window.resetsAt, format, now, historical)}
        </span>
      </div>
      {capacity && (
        <div className={cn(ROW, COLUMNS[format], "pb-1")}>
          <span className="col-span-3 col-start-2 truncate text-xs tabular-nums text-neutral-500">{capacity}</span>
        </div>
      )}
    </>
  );
};

/** The logins an agent's table shows: its accounts and the System login, else the agent's own reading. */
function loginsOf(agent: AgentUsage): Array<AgentUsage | UsageAccount> {
  if (!agent.accounts?.length) return [agent];
  return agent.system ? [...agent.accounts, agent.system] : agent.accounts;
}

/** A reading that no longer follows the clock: the last one known of a login that does not answer. */
const isHistorical = (reading: Pick<AgentUsage | UsageAccount, "stale" | "lastKnown">): boolean => reading.stale || !!reading.lastKnown;

/** Whether some window of the agent draws the even-pace mark. */
function showsPace(agent: AgentUsage, now: number): boolean {
  if (!agent.accounts?.length && minutesSince(agent.asOf, now) > STALE_MIN) return false;
  return loginsOf(agent).some(
    (login) => !isHistorical(login) && normalizeUsageWindows(agent.id, login).some((w) => usagePace(w, now) !== null)
  );
}

/** One login: its name over its windows. A pooled agent has a single one, without a name. */
const Login: React.FC<{
  name?: string;
  plan?: string | null;
  agentId: string;
  reading: Pick<AgentUsage | UsageAccount, "session" | "weekly" | "scopedWindows" | "lastKnown" | "stale" | "asOf">;
  login: UsageAccount | AgentUsage;
  muted: boolean;
  format: UsageResetFormat;
  now: number;
}> = ({ name, plan, agentId, reading, login, muted, format, now }) => {
  const historical = isHistorical(reading);
  const windows = normalizeUsageWindows(agentId, reading.lastKnown ?? reading);
  const asOf = reading.lastKnown?.asOf ?? reading.asOf;
  const age = historical && windows.length > 0 ? relativeTime(asOf, now) || "Last known" : null;
  return (
    <div role="rowgroup" aria-label={name}>
      {(name !== undefined || age) && (
        <div className="flex h-6 items-center gap-2">
          {name !== undefined && <span className="min-w-0 truncate text-ui font-medium text-neutral-100">{name}</span>}
          {plan && <span className="shrink-0 text-xs text-neutral-500">{plan}</span>}
          {age && (
            <Badge tone="warn" className="ml-auto" title={`Last known usage${asOf ? `, read ${new Date(asOf).toLocaleString()}` : ""}`}>
              {age}
            </Badge>
          )}
        </div>
      )}
      <LoginExpiryWarning login={login} now={now} className="py-1" />
      {windows.length === 0 ? (
        <p className="flex h-6 items-center text-xs text-neutral-500">No reading yet</p>
      ) : (
        windows.map((w) => (
          <WindowRow key={w.id} window={w} muted={muted || historical} historical={historical} format={format} now={now} />
        ))
      )}
    </div>
  );
};

const AgentLimits: React.FC<{ agent: AgentUsage }> = ({ agent }) => {
  // Ticks with the shared minute timer, so ages and countdowns move while the panel stays open.
  const now = useUsageNow();
  const [format] = useUsageResetFormat();
  const accounts = agent.accounts ?? [];
  const hasData = Boolean(agent.asOf) && (agent.session || agent.weekly || agent.scopedWindows?.length || accounts.length > 0);
  const isOld = Boolean(agent.asOf) && minutesSince(agent.asOf, now) > STALE_MIN;
  const label = labelForAgent(agent.id);
  return (
    <section role="table" aria-label={`${label} limits`} className="min-w-0">
      <header className="mb-1 flex h-7 items-center gap-2">
        <span className="flex w-4 shrink-0 justify-center">{getRegistryIcon("agent", agent.id, 16)}</span>
        <h3 className="min-w-0 truncate text-sm font-medium text-neutral-50">{label}</h3>
        {/* Each account carries its own plan; shown here only when pooled. */}
        {accounts.length === 0 && agent.plan && <span className="shrink-0 text-xs text-neutral-500">{agent.plan}</span>}
        <span className={cn("ml-auto shrink-0 text-xs", !hasData || isOld ? "text-warn" : "text-neutral-500")}>
          {!hasData ? "Signed in, reading usage…" : isOld ? `Updated ${relativeTime(agent.asOf, now)}` : RESET_HEADING[format]}
        </span>
      </header>
      <div className="flex flex-col gap-2.5 md:pl-6">
        {accounts.length > 0 ? (
          <>
            {accounts.map((a) => (
              <Login
                key={a.id}
                name={shortAccountLabel(a.label) || a.id}
                plan={a.plan}
                agentId={agent.id}
                reading={a}
                login={a}
                muted={false}
                format={format}
                now={now}
              />
            ))}
            {/* The System (daemon-home) login pools into the worst-account head
                numbers, so it must be visible — hidden, it can drive the chip
                above every listed account. */}
            {agent.system && (
              <Login
                name={shortAccountLabel(agent.system.label) || agent.system.id}
                plan={agent.system.plan}
                agentId={agent.id}
                reading={agent.system}
                login={agent.system}
                muted={false}
                format={format}
                now={now}
              />
            )}
          </>
        ) : (
          <Login agentId={agent.id} reading={agent} login={agent} muted={!hasData || isOld} format={format} now={now} />
        )}
      </div>
    </section>
  );
};

/** About how many rows an agent takes: what the columns are balanced by. */
function rowsOf(agent: AgentUsage): number {
  const windows = (src: Pick<AgentUsage, "session" | "weekly" | "scopedWindows" | "lastKnown">) =>
    Math.max(1, normalizeUsageWindows(agent.id, src.lastKnown ?? src).length);
  return 2 + (agent.accounts?.length ? loginsOf(agent).reduce((sum, login) => sum + 1.4 + windows(login), 0) : windows(agent));
}

/** Past this many rows one column is a screenful: two are read at a glance. */
const ONE_COLUMN_ROWS = 17;

/** The agents in one column, or two of about the same height, in their own order. */
export function limitColumns(agents: readonly AgentUsage[]): AgentUsage[][] {
  const total = agents.reduce((sum, agent) => sum + rowsOf(agent), 0);
  if (agents.length < 2 || total <= ONE_COLUMN_ROWS) return [[...agents]];
  let best = 1;
  let bestGap = Infinity;
  let left = 0;
  for (let cut = 1; cut < agents.length; cut += 1) {
    left += rowsOf(agents[cut - 1]!);
    const gap = Math.abs(total - 2 * left);
    if (gap < bestGap) {
      best = cut;
      bestGap = gap;
    }
  }
  return [agents.slice(0, best), agents.slice(best)];
}

/**
 * Every login's quota windows as one table: agent, account, then a row per
 * window with its bar, its share and its reset in the same columns throughout.
 */
export const UsageLimitsTab: React.FC<{ columns: AgentUsage[][]; missing: readonly string[] }> = ({ columns, missing }) => {
  const now = useUsageNow();
  // The mark is explained only where one shows: many plans state no window length.
  const paced = columns.flat().some((agent) => showsPace(agent, now));
  return (
  <div className="px-3 pb-2 pt-1">
    <div className={cn("grid gap-x-8 gap-y-5", columns.length > 1 && "md:grid-cols-2")}>
      {columns.map((agents) => (
        <div key={agents[0]?.id} className="flex min-w-0 flex-col gap-5">
          {agents.map((agent) => (
            <AgentLimits key={agent.id} agent={agent} />
          ))}
        </div>
      ))}
    </div>
    {missing.length > 0 && (
      <ul className="mt-5 flex flex-col gap-1.5">
        {missing.map((id) => (
          <li key={id} className="flex items-start gap-2 text-ui text-neutral-400">
            <span className="flex h-5 w-4 shrink-0 items-center justify-center opacity-50">{getRegistryIcon("agent", id, 16)}</span>
            <span className="min-w-0 [overflow-wrap:anywhere]">
              {labelForAgent(id)} — not logged in <span className="text-neutral-500">({usageLoginHint(id)})</span>
            </span>
          </li>
        ))}
      </ul>
    )}
    {paced && (
      <p className="mt-4 flex items-center gap-2 text-xs text-neutral-500">
        <span aria-hidden className="h-2.5 w-0.5 shrink-0 rounded-full bg-neutral-300" />
        An even pace: past the mark, a limit fills before it resets.
      </p>
    )}
  </div>
  );
};
