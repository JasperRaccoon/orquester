import React from "react";
import { ArrowDown, ArrowUp } from "lucide-react";
import type { SystemResourcesResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { Sparkline, useResourceHistory, type ResourceSample } from "./sparkline";
import { levelTone } from "./SystemResources";
import { barWidth, formatBitRate, formatByteRate, formatBytes, formatPercent } from "./system-format";

/**
 * The figures follow the space they get, not the viewport: the Settings page
 * is much narrower than the window beside its nav.
 */
export const RESOURCE_GRID = "grid gap-x-6 gap-y-6 sm:gap-x-8 [grid-template-columns:repeat(auto-fit,minmax(min(100%,9.25rem),1fr))]";

const Resource: React.FC<{
  label: string;
  title?: string;
  value: string;
  /** Share of a limit; undefined for a rate, which has none. */
  percent?: number | null;
  spark: ReadonlyArray<number | null>;
  sparkMax?: number;
  sparkTitle: string;
  detail: React.ReactNode;
  footer?: React.ReactNode;
}> = ({ label, title, value, percent, spark, sparkMax, sparkTitle, detail, footer }) => {
  const unknown = value === "—";
  const tone = percent === undefined ? "text-neutral-400" : levelTone(percent);
  return (
    <div className="flex min-w-0 flex-col" title={title}>
      <div className="flex items-baseline justify-between gap-3">
        <span className="truncate text-ui text-neutral-400">{label}</span>
        <span className={cn("shrink-0 text-title font-medium tabular-nums", unknown ? "text-neutral-500" : "text-neutral-50")}>{value}</span>
      </div>
      <div className={cn("mt-1.5", tone)} title={sparkTitle}>
        <Sparkline values={spark} max={sparkMax} className="h-9" />
      </div>
      {/* The chart's own ground line doubles as the meter of what is used. */}
      <div className="h-[3px] w-full overflow-hidden rounded-full bg-neutral-800">
        <div
          className={cn("h-full rounded-full bg-current transition-[width] duration-500 ease-out-expo motion-reduce:transition-none", tone)}
          style={{ width: barWidth(percent) }}
        />
      </div>
      {/* Wraps rather than truncating: a narrow column still says how much is free. */}
      <p className="mt-2 text-xs tabular-nums text-neutral-500 [overflow-wrap:anywhere]">{detail}</p>
      {footer && <p className="flex flex-wrap items-center gap-x-3 text-xs tabular-nums text-neutral-500">{footer}</p>}
    </div>
  );
};

/**
 * CPU, memory, workspaces disk and network side by side, each with its last
 * two minutes. Neutral until something runs out of room: warn from 75%, danger
 * from 90%. The rates (disk I/O, network) have no limit to be close to.
 */
export const HostResources: React.FC<{ resources: SystemResourcesResponse; history: readonly ResourceSample[] }> = ({ resources, history }) => {
  const { cpu, memory, workspacesDisk: disk, diskIo, network } = resources;
  const memUsed = Math.max(0, memory.totalBytes - memory.availableBytes);
  const memPercent = memory.totalBytes > 0 ? memory.usedPercent : null;
  const diskUsed =
    disk.totalBytes == null || disk.freeBytes == null ? null : Math.max(0, disk.totalBytes - disk.freeBytes);

  return (
    <div className={RESOURCE_GRID}>
      <Resource
        label="CPU"
        value={formatPercent(cpu.percent)}
        percent={cpu.percent}
        spark={history.map((s) => s.cpu)}
        sparkMax={100}
        sparkTitle="CPU load, last two minutes"
        detail={`${cpu.cores} logical core${cpu.cores === 1 ? "" : "s"}`}
        footer={resources.loadAverage && <span title="Load average over 1 minute">Load {resources.loadAverage[0].toFixed(2)}</span>}
      />
      <Resource
        label="Memory"
        value={formatPercent(memPercent)}
        percent={memPercent}
        spark={history.map((s) => s.memory)}
        sparkMax={100}
        sparkTitle="Memory in use, last two minutes"
        detail={memory.totalBytes > 0 ? `${formatBytes(memory.availableBytes)} available of ${formatBytes(memory.totalBytes)}` : "Size unknown"}
        footer={memory.totalBytes > 0 && `${formatBytes(memUsed)} used`}
      />
      <Resource
        label="Workspaces disk"
        title={`${disk.path}: ${formatBytes(diskUsed)} used`}
        value={formatPercent(disk.usedPercent)}
        percent={disk.usedPercent}
        spark={history.map((s) => s.diskIo)}
        sparkTitle="Disk activity (reads and writes), last two minutes"
        detail={
          disk.totalBytes == null
            ? "Size unknown: this volume could not be measured"
            : `${formatBytes(disk.freeBytes)} free of ${formatBytes(disk.totalBytes)}`
        }
        footer={
          diskIo !== undefined && (
            <>
              <span title="Read from disk">Read {formatByteRate(diskIo?.readBps)}</span>
              <span title="Written to disk">Write {formatByteRate(diskIo?.writeBps)}</span>
            </>
          )
        }
      />
      <Resource
        label="Network"
        value={network ? formatBitRate(network.rxBps + network.txBps) : "—"}
        spark={history.map((s) => s.network)}
        sparkTitle="Network traffic in both directions, last two minutes"
        detail={network === undefined ? "This daemon does not report network traffic" : "All physical interfaces"}
        footer={
          network !== undefined && (
            <>
              <span className="inline-flex items-center gap-0.5" title="Received">
                <ArrowDown size={12} aria-hidden /> {formatBitRate(network?.rxBps)}
              </span>
              <span className="inline-flex items-center gap-0.5" title="Sent">
                <ArrowUp size={12} aria-hidden /> {formatBitRate(network?.txBps)}
              </span>
            </>
          )
        }
      />
    </div>
  );
};

/** {@link HostResources} keeping its own history, for a surface that shows nothing else of the host. */
export const HostResourceCards: React.FC<{ resources: SystemResourcesResponse }> = ({ resources }) => (
  <HostResources resources={resources} history={useResourceHistory(resources)} />
);
