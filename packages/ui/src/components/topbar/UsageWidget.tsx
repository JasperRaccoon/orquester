import React, { useContext, useState } from "react";
import { ArrowUpRight, RefreshCw, Settings2 } from "lucide-react";
import { usageAgentEnabled } from "@orquester/config";
import type { AgentUsage } from "@orquester/api";
import { AdaptiveMenu, Button, DropdownContext, IconButton, Segmented } from "../ui";
import { getRegistryIcon } from "../../icons";
import { useUsageNow } from "../../hooks";
import { useAppStore } from "../../store/app";
import { cn } from "../../lib/cn";
import { relativeTime } from "../../lib/relative-time";
import { UsageCostTab, usePopoverCost } from "./UsageCostTab";
import { limitColumns, UsageLimitsTab } from "./UsageLimitsTab";
import { barClass, formatChipWindows, formatClock, labelForAgent, missingUsageAgents, pickDriver } from "./usage-format";

type UsageTab = "windows" | "cost";

const TABS = [
  { value: "windows", label: "Limits" },
  { value: "cost", label: "Cost" }
] as const;

/** The panel's first row: which of its two views, how fresh it is, and the ways out of it. */
const PanelHeader: React.FC<{
  tab: UsageTab;
  onTab: (tab: UsageTab) => void;
  asOf: string | undefined;
  onRefresh: () => Promise<void>;
}> = ({ tab, onTab, asOf, onRefresh }) => {
  const openUsageView = useAppStore((s) => s.openUsageView);
  const openSettings = useAppStore((s) => s.openSettings);
  const { close } = useContext(DropdownContext);
  const now = useUsageNow();
  const [refreshing, setRefreshing] = useState(false);
  return (
    <div className="flex flex-wrap items-center gap-1 px-2 pb-2 pt-1.5">
      <Segmented size="sm" label="Usage view" value={tab} options={TABS} onChange={onTab} />
      <span className="ml-1 min-w-0 flex-1 truncate text-xs text-neutral-500 max-md:order-last max-md:basis-full max-md:pt-1" title={asOf ? `Read at ${formatClock(asOf)}` : undefined}>
        {asOf ? `Updated ${relativeTime(asOf, now)}` : "Updating…"}
      </span>
      <IconButton
        label="Refresh usage"
        className="max-md:ml-auto"
        disabled={refreshing}
        onClick={() => {
          setRefreshing(true);
          void onRefresh().finally(() => setRefreshing(false));
        }}
      >
        <RefreshCw size={14} className={cn(refreshing && "animate-spin motion-reduce:animate-none")} />
      </IconButton>
      <IconButton
        label="Usage settings"
        onClick={() => {
          close();
          openSettings("usage");
        }}
      >
        <Settings2 size={14} />
      </IconButton>
      <Button
        size="sm"
        variant="ghost"
        className="gap-1 px-2"
        onClick={() => {
          close();
          openUsageView(tab === "cost" ? "cost" : "limits");
        }}
      >
        Open usage
        <ArrowUpRight size={13} aria-hidden />
      </Button>
    </div>
  );
};

/** The driving agent's windows as two hair-thin bars: how full, before any number is read. */
const ChipBars: React.FC<{ agent: AgentUsage }> = ({ agent }) => {
  const windows = [agent.session, agent.weekly].filter((w) => w !== null && w !== undefined);
  return (
    <span aria-hidden className="flex w-6 shrink-0 flex-col gap-[3px]">
      {(windows.length > 0 ? windows : [null]).map((w, i) => (
        <span key={i} className={cn("overflow-hidden rounded-full bg-neutral-700", windows.length > 1 ? "h-[3px]" : "h-1")}>
          {w && (
            <span
              className={cn("block h-full rounded-full transition-[width] duration-500 ease-out-expo motion-reduce:transition-none", barClass(w.percent))}
              style={{ width: `${Math.max(0, Math.min(100, w.percent))}%` }}
            />
          )}
        </span>
      ))}
    </span>
  );
};

/**
 * The top bar's usage chip and its popover (a bottom sheet on a phone).
 * `compact` (the phone header) drops the chip's agent icon under `sm`, so the
 * project name beside it keeps its room on a 320px screen.
 */
export const UsageWidget: React.FC<{ compact?: boolean }> = ({ compact = false }) => {
  const usage = useAppStore((s) => s.usage);
  const prefs = useAppStore((s) => s.appConfig.usage);
  const loadUsage = useAppStore((s) => s.loadUsage);
  const [tab, setTab] = useState<UsageTab>("windows");
  const cost = usePopoverCost();

  if (!prefs.enabled || !usage) return null;
  const agents = usage.agents.filter((a) => a.available && usageAgentEnabled(prefs, a.id));
  if (agents.length === 0) return null;

  const driver = pickDriver(agents, prefs.chip);
  if (!driver) return null;

  // Included agents that are enabled in prefs but aren't logged in (so not present
  // in the live snapshot) get a muted, actionable row in the panel.
  const missing = missingUsageAgents(prefs, usage.agents.map((a) => a.id));
  // Honest "as of": the most recent successful reading among the shown agents.
  const freshestAsOf = agents
    .map((a) => a.asOf)
    .filter((x): x is string => !!x)
    .sort()
    .at(-1);

  const chipText = formatChipWindows(driver);
  const trigger = (
    <span
      title={`${labelForAgent(driver.id)} usage: ${chipText}`}
      className={cn(
        "flex h-7 items-center gap-2 whitespace-nowrap rounded-md px-2 text-xs font-medium tabular-nums text-neutral-200 transition-colors duration-150 can-hover:hover:bg-neutral-800 active:bg-neutral-800",
        compact && "h-10 max-sm:gap-1.5 max-sm:px-1.5"
      )}
    >
      <span className={cn("flex shrink-0", compact && "max-sm:hidden")}>{getRegistryIcon("agent", driver.id, 14)}</span>
      <ChipBars agent={driver} />
      <span className={cn(compact && "max-[359px]:sr-only")}>
        <span className="sr-only">Usage </span>
        {chipText}
      </span>
    </span>
  );

  // The content carries the panel's width and the dropdown is `w-max` around
  // it, so it follows the view shown. The phone's sheet ignores both.
  const columns = limitColumns(agents);
  const width = tab === "cost" ? "md:w-[26rem]" : columns.length > 1 ? "md:w-[min(56rem,calc(100vw_-_2rem))]" : "md:w-[28rem]";

  return (
    <AdaptiveMenu title="Usage" ariaLabel="Usage" role="dialog" trigger={trigger} align="right" width="w-max">
      {/* `max-w-full` gives back the vertical scrollbar's width when the panel is taller than the viewport. */}
      <div className={cn("md:max-w-full", width)}>
        <PanelHeader
          tab={tab}
          onTab={setTab}
          asOf={freshestAsOf}
          onRefresh={() => {
            if (tab === "cost") cost.load(true);
            return loadUsage(true);
          }}
        />
        <div key={tab} className="animate-fade-in motion-reduce:animate-none">
          {tab === "windows" ? (
            <UsageLimitsTab columns={columns} missing={missing} />
          ) : (
            <UsageCostTab summary={cost.summary} failed={cost.failed} load={cost.load} />
          )}
        </div>
      </div>
    </AdaptiveMenu>
  );
};
