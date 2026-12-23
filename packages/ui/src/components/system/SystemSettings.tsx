import React, { useEffect, useMemo, useState } from "react";
import { AlertTriangle, ChevronRight, RefreshCw, ServerOff, XCircle } from "lucide-react";
import type { SystemPortsResponse, SystemProcessesResponse, SystemResourcesResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { EmptyState, Notice, SettingsSection } from "../settings/primitives";
import { Button, Glide, IconButton, Skeleton, SkeletonRows } from "../ui";
import { AgentHostRestart } from "./AgentHostRestart";
import { HostResources, RESOURCE_GRID } from "./HostResourceCards";
import { hostProblems, trackBusy, type BusySince, type HostProblem } from "./host-problems";
import { OrquesterCore } from "./OrquesterCore";
import { PortsTable } from "./PortsTable";
import { SystemUnsupported } from "./SystemResources";
import { StorageView } from "./storage/StorageView";
import { TaskManager } from "./TaskManager";
import { useResourceHistory } from "./sparkline";
import { formatDuration } from "./system-format";
import {
  SYSTEM_POLL_MS,
  useSystemPollEnabled,
  useSystemPorts,
  useSystemProcesses,
  useSystemResources,
  type SystemPoll
} from "./use-system-status";

export interface HostStatus {
  /** False while the daemon is unreachable — nothing polls then. */
  live: boolean;
  resources: SystemPoll<SystemResourcesResponse>;
  processes: SystemPoll<SystemProcessesResponse>;
  ports: SystemPoll<SystemPortsResponse>;
  /** A refresh the user asked for is under way (never a poll's own tick: that would blink). */
  refreshing: boolean;
  refreshAll: () => void;
  /** When the latest resources or process payload arrived. */
  updatedAt: Date | null;
}

/**
 * The three host polls, owned by whichever surface shows them. Everything here
 * is polled (there are no push events for it) and only while that surface is
 * mounted — SettingsModal renders one page at a time, so leaving the page or
 * closing the modal stops the polling.
 */
export function useHostStatus(): HostStatus {
  const live = useSystemPollEnabled(true);
  const resources = useSystemResources(live);
  const processes = useSystemProcesses(live);
  const ports = useSystemPorts(live);
  const [updatedAt, setUpdatedAt] = useState<Date | null>(null);
  useEffect(() => {
    if (resources.data || processes.data) setUpdatedAt(new Date());
  }, [resources.data, processes.data]);
  const loading = resources.loading || processes.loading || ports.loading;
  const [asked, setAsked] = useState(false);
  useEffect(() => {
    if (!loading) setAsked(false);
  }, [loading]);
  return {
    live,
    resources,
    processes,
    ports,
    refreshing: asked && loading,
    refreshAll: () => {
      setAsked(true);
      resources.refresh();
      processes.refresh();
      ports.refresh();
    },
    updatedAt
  };
}

/** Whether the page is live, when it last heard, and a manual refresh, for the page header. */
export const HostStatusControls: React.FC<{ status: HostStatus }> = ({ status }) => {
  const seconds = Math.round(SYSTEM_POLL_MS / 1000);
  return (
    <>
      <span
        className="flex items-center gap-2 text-xs tabular-nums text-neutral-500"
        title={status.live ? `Refreshed every ${seconds}s while this page is open` : "Not connected to the daemon: polling is paused"}
      >
        <span aria-hidden className={cn("h-1.5 w-1.5 rounded-full", status.live ? "bg-ok" : "bg-neutral-600")} />
        {status.live ? "Live" : "Paused"}
        {status.updatedAt && <span className="hidden sm:inline">{status.updatedAt.toLocaleTimeString()}</span>}
      </span>
      <IconButton label="Refresh host status" disabled={status.refreshing} onClick={status.refreshAll}>
        <RefreshCw size={14} className={cn(status.refreshing && "animate-spin motion-reduce:animate-none")} />
      </IconButton>
    </>
  );
};

const Failed: React.FC<{ what: string; message: string }> = ({ what, message }) => (
  <Notice tone="danger" title={`Could not read ${what}`}>
    <p className="[overflow-wrap:anywhere]">{message}</p>
    <p className="text-neutral-500">It is read again every {Math.round(SYSTEM_POLL_MS / 1000)}s, or use Refresh above.</p>
  </Notice>
);

/** The shape of the four resource columns while the first reading is on its way. */
const ResourcesSkeleton: React.FC = () => (
  <div role="status" aria-label="Reading resources" className={cn(RESOURCE_GRID, "animate-pulse motion-reduce:animate-none")}>
    {[0, 1, 2, 3].map((i) => (
      <div key={i} className="space-y-3">
        <div className="flex justify-between">
          <Skeleton className="w-1/3" />
          <Skeleton className="h-4 w-10" />
        </div>
        <Skeleton className="h-9 w-full" />
        <Skeleton className="w-2/3" />
      </div>
    ))}
  </div>
);

/** What needs a person, before any figure. Nothing at all while the host is well. */
const HostProblems: React.FC<{ problems: readonly HostProblem[]; onShow: (target: NonNullable<HostProblem["target"]>) => void }> = ({
  problems,
  onShow
}) => {
  if (problems.length === 0) return null;
  return (
    <section aria-label="Needs attention" className="animate-rise motion-reduce:animate-none">
      <ul className="divide-y divide-neutral-800 rounded-lg border border-neutral-800">
        {problems.map(({ id, tone, title, detail, target }) => (
          <li key={id} className="flex items-center gap-3 px-3.5 py-2.5">
            {tone === "danger" ? (
              <XCircle size={16} aria-hidden className="shrink-0 text-danger" />
            ) : (
              <AlertTriangle size={16} aria-hidden className="shrink-0 text-warn" />
            )}
            <div className="min-w-0 flex-1">
              <p className="text-ui font-medium tabular-nums text-neutral-50 [overflow-wrap:anywhere]">{title}</p>
              <p className="text-xs tabular-nums text-neutral-400 [overflow-wrap:anywhere]">{detail}</p>
            </div>
            {target && (
              <Button size="sm" variant="secondary" className="shrink-0" onClick={() => onShow(target)}>
                <span className="max-sm:sr-only">{"pid" in target ? "Show process" : "Show what fills it"}</span>
                <ChevronRight size={14} aria-hidden className="sm:hidden" />
              </Button>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
};

type HostTab = "processes" | "ports" | "storage";

const TABS: readonly HostTab[] = ["processes", "ports", "storage"];

const TabButton: React.FC<{
  id: HostTab;
  active: boolean;
  count?: number;
  onSelect: (tab: HostTab) => void;
  children: React.ReactNode;
}> = ({ id, active, count, onSelect, children }) => (
  <button
    type="button"
    role="tab"
    id={`host-tab-${id}`}
    aria-selected={active}
    aria-controls={`host-panel-${id}`}
    tabIndex={active ? 0 : -1}
    data-glide={active ? "" : undefined}
    onClick={() => onSelect(id)}
    onKeyDown={(event) => {
      const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
      if (step === 0) return;
      event.preventDefault();
      const next = TABS[(TABS.indexOf(id) + step + TABS.length) % TABS.length];
      onSelect(next);
      document.getElementById(`host-tab-${next}`)?.focus();
    }}
    className={cn(
      "relative inline-flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-md px-3 text-ui font-medium",
      "transition-colors duration-150 coarse:h-10",
      "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
      active ? "text-neutral-50" : "text-neutral-400 can-hover:hover:text-neutral-200"
    )}
  >
    {children}
    {count !== undefined && <span className="text-xs font-normal tabular-nums text-neutral-500">{count}</span>}
  </button>
);

/** One line on what a tab shows and does. */
const TabIntro: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <p className="max-w-[72ch] text-pretty text-xs leading-relaxed text-neutral-400">{children}</p>
);

/** The status line under the table: counts, load, uptime and who/where the daemon runs. */
const HostFooter: React.FC<{
  resources: SystemResourcesResponse | null;
  processes: SystemProcessesResponse | null;
}> = ({ resources, processes }) => {
  const list = processes?.processes ?? [];
  const running = list.filter((proc) => proc.state === "running").length;
  const host = resources?.host;
  const items: React.ReactNode[] = [];
  if (processes) {
    items.push(`${list.length} processes`, `${running} running`);
  }
  if (resources?.loadAverage) {
    items.push(<span title="Load average over 1, 5 and 15 minutes">Load {resources.loadAverage.map((n) => n.toFixed(2)).join("  ")}</span>);
  }
  if (resources?.uptimeSeconds !== undefined) {
    items.push(`Up ${formatDuration(resources.uptimeSeconds)}`);
  }
  if (host) {
    items.push(host.user ? `${host.user}@${host.hostname}` : host.hostname, `Linux ${host.kernel} ${host.arch}`);
  }
  if (items.length === 0) return null;
  return (
    <footer className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-neutral-800 pt-4 text-xs tabular-nums text-neutral-500">
      {items.map((item, index) => (
        // `pre-wrap` keeps the load figures' double spaces yet lets a long hostname wrap.
        <span key={index} className="min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere]">
          {item}
        </span>
      ))}
    </footer>
  );
};

/** Orquester's core processes, host resources, every process, and listening ports. */
export const HostStatusView: React.FC<{ status: HostStatus }> = ({ status }) => {
  const { resources, processes, ports } = status;
  const [tab, setTab] = useState<HostTab>("processes");
  const [selectedPid, setSelectedPid] = useState<number | null>(null);
  const history = useResourceHistory(resources.data);
  const [busySince, setBusySince] = useState<BusySince>(() => new Map());
  const cores = resources.data?.cpu.cores;
  useEffect(() => {
    if (processes.data && cores) setBusySince((previous) => trackBusy(previous, processes.data!.processes, cores, Date.now()));
  }, [processes.data, cores]);
  const problems = useMemo(
    () =>
      hostProblems({
        resources: resources.data?.supported ? resources.data : null,
        processes: processes.data?.supported ? processes.data : null,
        cpuHistory: history.map((sample) => sample.cpu),
        busySince,
        now: Date.now()
      }),
    [resources.data, processes.data, history, busySince]
  );

  // The three routes share one host gate, so any settled response answers it.
  const settled = resources.data ?? processes.data ?? ports.data;
  const unavailable = resources.unavailable && processes.unavailable && ports.unavailable;

  if (unavailable) {
    return (
      <EmptyState
        icon={<ServerOff size={20} />}
        title="This daemon does not report host status"
        description={
          <>
            It predates the <code className="text-neutral-400">/api/system</code> routes. Update it to see CPU,
            memory, processes and ports here.
          </>
        }
      />
    );
  }

  if (settled && !settled.supported) {
    return <SystemUnsupported what="Host status" />;
  }

  const showProcess = (pid: number) => {
    setTab("processes");
    setSelectedPid(pid);
  };
  const showTarget = (target: NonNullable<HostProblem["target"]>) => {
    if ("pid" in target) showProcess(target.pid);
    else setTab(target.tab);
    document.getElementById(`host-tab-${"pid" in target ? "processes" : target.tab}`)?.scrollIntoView({ block: "start" });
  };

  return (
    <>
      <HostProblems problems={problems} onShow={showTarget} />

      <section aria-label="Resources">
        {resources.data ? (
          <HostResources resources={resources.data} history={history} />
        ) : resources.error ? (
          <Failed what="resources" message={resources.error} />
        ) : (
          <ResourcesSkeleton />
        )}
      </section>

      <SettingsSection bare title="Orquester" description="What Orquester can't run without. Open one to see it in the process list.">
        {processes.data ? (
          <OrquesterCore snapshot={processes.data} selectedPid={selectedPid} onSelect={showProcess} />
        ) : processes.error ? (
          <Failed what="the process list" message={processes.error} />
        ) : (
          <SkeletonRows rows={3} label="Reading Orquester's processes" />
        )}
      </SettingsSection>

      <AgentHostRestart live={status.live} />

      <section className="space-y-3">
        <div
          role="tablist"
          aria-label="Host details"
          className="relative -ml-3 flex items-center gap-1 overflow-x-auto overscroll-x-contain [scrollbar-width:none] max-sm:ml-0"
        >
          <Glide active={tab} />
          <TabButton id="processes" active={tab === "processes"} count={processes.data?.processes.length} onSelect={setTab}>
            Processes
          </TabButton>
          <TabButton id="ports" active={tab === "ports"} count={ports.data?.ports.length} onSelect={setTab}>
            <span className="sm:hidden">Ports</span>
            <span className="hidden sm:inline">Listening ports</span>
          </TabButton>
          <TabButton id="storage" active={tab === "storage"} onSelect={setTab}>
            Storage
          </TabButton>
        </div>

        <div key={tab} role="tabpanel" id={`host-panel-${tab}`} aria-labelledby={`host-tab-${tab}`} className="animate-fade-in space-y-3 motion-reduce:animate-none">
          {tab === "processes" ? (
            <>
              <TabIntro>
                Everything running on the host. Open a row for its details; right-click or long-press it to stop it.
              </TabIntro>
              {processes.data ? (
                <TaskManager
                  snapshot={processes.data}
                  ports={ports.data}
                  memoryTotal={resources.data?.memory.totalBytes ?? 0}
                  selectedPid={selectedPid}
                  onSelect={setSelectedPid}
                  onChanged={processes.refresh}
                />
              ) : processes.error ? (
                <Failed what="the process list" message={processes.error} />
              ) : (
                <SkeletonRows rows={8} label="Reading the process list" />
              )}
            </>
          ) : tab === "storage" ? (
            <>
              <TabIntro>
                What fills each disk, as of its last scan. Open a folder to zoom in; right-click or long-press it for actions.
              </TabIntro>
              {/* Not part of the page's poll: it reads once on open, then follows `storage.changed` events. */}
              <StorageView />
            </>
          ) : (
            <>
              <TabIntro>
                TCP ports opened by Orquester's processes. Only 443 is reachable from outside the VPS, so these are addresses
                to copy, not links.
              </TabIntro>
              {ports.data ? (
                <PortsTable snapshot={ports.data} />
              ) : ports.error ? (
                <Failed what="listening ports" message={ports.error} />
              ) : (
                <SkeletonRows rows={4} icon={false} label="Reading listening ports" />
              )}
            </>
          )}
        </div>
      </section>

      <HostFooter resources={resources.data} processes={processes.data} />
    </>
  );
};

/**
 * Standalone host-status view (header + sections), kept for the package's
 * public export. Settings → Host status composes {@link useHostStatus} and
 * {@link HostStatusView} into its own page instead.
 */
export const SystemSettings: React.FC = () => {
  const status = useHostStatus();
  return (
    <div className="space-y-8">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <p className="text-title font-semibold text-neutral-50">Host status</p>
          <p className="text-xs text-neutral-500">
            Read live from the active daemon, refreshed every {Math.round(SYSTEM_POLL_MS / 1000)}s while this section is
            open.
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <HostStatusControls status={status} />
        </div>
      </div>
      <HostStatusView status={status} />
    </div>
  );
};
