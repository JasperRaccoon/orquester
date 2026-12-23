import React from "react";
import { Gauge, RefreshCw } from "lucide-react";
import type { AgentUsage, ProviderUsageWindow, UsageAccount } from "@orquester/api";
import { usageAgentEnabled } from "@orquester/config";
import { shortAccountLabel } from "../../lib/account-label";
import type { UsageResetFormat } from "../../lib/usage-display";
import { getRegistryIcon } from "../../icons";
import { useUsageNow, useUsageResetFormat } from "../../hooks";
import { useAppStore } from "../../store/app";
import { Button, Skeleton } from "../ui";
import { Badge, EmptyState } from "./primitives";
import { cn } from "../../lib/cn";
import { UsageAccountCard, maxWindowCount } from "../topbar/UsageAccountCard";
import {
  STALE_MIN,
  formatAgo,
  labelForAgent,
  minutesSince,
  missingUsageAgents,
  normalizeUsageWindows,
  providerWindowsToNormalized,
  usageLoginHint
} from "../topbar/usage-format";

/** Stable empty slice, so an agent with no live windows never churns props. */
const NO_PROVIDER_WINDOWS: readonly ProviderUsageWindow[] = [];

/** Per-account card inside an agent card (agents that pool several logins). */
const AccountBlock: React.FC<{
  agentId: string;
  account: UsageAccount;
  resetFormat: UsageResetFormat;
  now: number;
  showPace: boolean;
}> = ({ agentId, account, resetFormat, now, showPace }) => {
  const windows = normalizeUsageWindows(agentId, account.lastKnown ?? account);
  return (
    <UsageAccountCard
      name={shortAccountLabel(account.label) || account.id}
      meta={
        <>
          {account.stale && windows.length > 0 && <Badge tone="warn">Stale</Badge>}
          {account.plan && <Badge>{account.plan}</Badge>}
        </>
      }
      windows={windows}
      muted={account.stale || windows.length === 0}
      resetFormat={resetFormat}
      now={now}
      login={account}
      lastKnown={account.stale || !!account.lastKnown}
      asOf={account.lastKnown?.asOf ?? account.asOf}
      long
      showPace={showPace}
    />
  );
};

const AgentCard: React.FC<{
  agent: AgentUsage;
  hidden: boolean;
  resetFormat: UsageResetFormat;
  now: number;
  /** Merged `account.rate-limits.updated` windows for this agent (§7.7). */
  liveWindows: readonly ProviderUsageWindow[];
  showPace: boolean;
}> = ({ agent, hidden, resetFormat, now, liveWindows, showPace }) => {
  const accounts = agent.accounts ?? [];
  const pollWindows = normalizeUsageWindows(agent.id, agent.lastKnown ?? agent);
  // Windows an open chat thread reported through `account.rate-limits.updated`
  // (§7.7). They merge by window id — already done in the store — and anything
  // the daemon's own poll covers is dropped here rather than printed twice with
  // two slightly different readings.
  const providerWindows = providerWindowsToNormalized(
    agent.id,
    liveWindows,
    // The daemon's snapshot slots its pools as "session" / "weekly"; a provider
    // window with either of those ids is the same pool by another route.
    pollWindows.map((w) => w.id)
  );
  const ownWindows = [...pollWindows, ...providerWindows];
  const hasData = Boolean(agent.asOf) && (ownWindows.length > 0 || accounts.length > 0);
  const isOld = Boolean(agent.asOf) && minutesSince(agent.asOf, now) > STALE_MIN;
  const muted = !hasData || isOld || agent.stale;

  return (
    <article>
      <header className="flex items-center gap-3 pb-3">
        <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-neutral-800/70 text-neutral-200">
          {getRegistryIcon("agent", agent.id, 18)}
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1.5">
            <p className="truncate text-sm font-medium text-neutral-50">{labelForAgent(agent.id)}</p>
            {agent.plan && <Badge>{agent.plan}</Badge>}
          </div>
          <p className="truncate text-xs text-neutral-400">
            {!hasData
              ? "Signed in, reading usage…"
              : agent.asOf
                ? `Updated ${formatAgo(agent.asOf, now)}`
                : null}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {hasData && (isOld || agent.stale) && (
            <Badge
              tone="warn"
              title={
                agent.stale
                  ? "The token or log behind this reading has expired; showing the last-known numbers."
                  : `No fresh reading for over ${STALE_MIN} minutes; showing the last-known numbers.`
              }
            >
              Stale
            </Badge>
          )}
          {hidden && <Badge title="Turned off below, so it stays out of the top-bar chip and panel.">Hidden</Badge>}
        </div>
      </header>
      <div className="space-y-2">
        {accounts.length > 0 || agent.system ? (
          <>
            {accounts.map((a) => (
              <AccountBlock
                key={a.id}
                agentId={agent.id}
                account={a}
                resetFormat={resetFormat}
                now={now}
                showPace={showPace}
              />
            ))}
            {/* The System (daemon-home) login pools into the head numbers, so it
                stays visible here for the same reason as in the top-bar panel. */}
            {agent.system && (
              <AccountBlock
                key={agent.system.id}
                agentId={agent.id}
                account={agent.system}
                resetFormat={resetFormat}
                now={now}
                showPace={showPace}
              />
            )}
            {/* A pooling agent still gets its live provider windows: they are
                per credential, not per account, so they sit below the cards
                rather than inside one. */}
            {providerWindows.length > 0 && (
              <UsageAccountCard
                windows={providerWindows}
                muted={muted}
                resetFormat={resetFormat}
                now={now}
                long
                showPace={showPace}
              />
            )}
          </>
        ) : ownWindows.length > 0 ? (
          <UsageAccountCard
            windows={ownWindows}
            muted={muted}
            resetFormat={resetFormat}
            now={now}
            long
            login={agent}
            lastKnown={agent.stale || !!agent.lastKnown}
            asOf={agent.lastKnown?.asOf ?? agent.asOf}
            showPace={showPace}
          />
        ) : (
          <p className="rounded-lg bg-neutral-800/40 px-4 py-3 text-xs text-neutral-400">No quota windows reported yet.</p>
        )}
      </div>
    </article>
  );
};

/** An agent with no login: named once, with what would show its quota. */
const MissingRow: React.FC<{ id: string }> = ({ id }) => (
  <article className="flex items-center gap-3">
    <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-neutral-800/50 text-neutral-400">
      {getRegistryIcon("agent", id, 18)}
    </span>
    <div className="min-w-0 flex-1">
      <p className="truncate text-sm font-medium text-neutral-200">{labelForAgent(id)}</p>
      <p className="text-pretty text-xs leading-relaxed text-neutral-400">Not signed in. To see its quota, {usageLoginHint(id)}.</p>
    </div>
  </article>
);

/** Two agents' worth of windows, before the first reading. */
const OverviewSkeleton: React.FC = () => (
  <div role="status" aria-label="Reading usage" className="animate-pulse space-y-8 motion-reduce:animate-none">
    {[0, 1].map((index) => (
      <div key={index} className="space-y-3">
        <div className="flex items-center gap-3">
          <Skeleton className="h-8 w-8 rounded-lg" />
          <Skeleton className="w-32" />
        </div>
        <Skeleton className="h-24 w-full rounded-lg" />
      </div>
    ))}
  </div>
);

/**
 * The wide usage overview in Settings → Usage: one group per reporting agent in
 * a CSS multi-column masonry (single column on mobile, two from `lg` up, with
 * three-window agents spanning both — no JS layout, so groups keep their
 * natural height and never scroll sideways).
 *
 * Unlike the top-bar panel this shows every reporting agent, marking the ones
 * switched off below as "Hidden" rather than dropping them — the toggles sit
 * right underneath, so one vanishing on toggle reads as data loss.
 *
 * The refresh control and reset-time format live in the page header
 * (`UsageSettings`), which owns the refresh state and passes it down so the
 * empty state can say "reading…" instead of "no reading".
 */
export const UsageOverview: React.FC<{
  refreshing: boolean;
  onRefresh: () => void;
  /** Mark each window's even-spend pace (the Usage view's Limits tab; off in Settings). */
  showPace?: boolean;
}> = ({ refreshing, onRefresh, showPace = false }) => {
  const usage = useAppStore((s) => s.usage);
  const prefs = useAppStore((s) => s.appConfig.usage);
  const providerRateLimits = useAppStore((s) => s.providerRateLimits);
  // Shared, persisted display format — the header's picker writes the same store.
  const [resetFormat] = useUsageResetFormat();
  const now = useUsageNow();

  const agents = (usage?.agents ?? []).filter((a) => a.available);
  const missing = missingUsageAgents(prefs, (usage?.agents ?? []).map((a) => a.id));

  if (!usage) {
    /* No snapshot at all: never loaded, the read failed, or the daemon is
       older than this client. Deliberately NOT the per-agent "Not signed
       in" rows — that claim would be fabricated from an absent reading. */
    return refreshing ? (
      <OverviewSkeleton />
    ) : (
      <EmptyState
        icon={<Gauge size={22} />}
        title="No usage reading yet"
        description="Refresh to try again. An older server may not report usage at all."
        action={
          <Button size="sm" variant="secondary" onClick={onRefresh}>
            <RefreshCw size={13} /> Refresh
          </Button>
        }
      />
    );
  }

  if (agents.length === 0 && missing.length === 0) {
    return <EmptyState icon={<Gauge size={22} />} title="No agent is reporting usage yet" />;
  }

  return (
    <div className="columns-1 gap-x-6 lg:columns-2 [&>*:last-child]:mb-0">
      {agents.map((a) => (
        // A three-window agent (Claude) spans both columns, so its windows sit
        // side by side at a readable width instead of wrapping their resets.
        <div key={a.id} className={cn("mb-8 break-inside-avoid", maxWindowCount(a) >= 3 && "[column-span:all]")}>
          <AgentCard
            agent={a}
            hidden={!usageAgentEnabled(prefs, a.id)}
            resetFormat={resetFormat}
            now={now}
            liveWindows={providerRateLimits[a.id] ?? NO_PROVIDER_WINDOWS}
            showPace={showPace}
          />
        </div>
      ))}
      {/* Under the groups rather than in a column: a hole beside one reads as something missing. */}
      {missing.length > 0 && (
        <div className="grid gap-x-6 gap-y-5 [column-span:all] lg:grid-cols-2">
          {missing.map((id) => (
            <MissingRow key={id} id={id} />
          ))}
        </div>
      )}
    </div>
  );
};
