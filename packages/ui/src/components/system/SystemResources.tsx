import React from "react";
import { Cpu, HardDrive, MemoryStick } from "lucide-react";
import type { SystemResourcesResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { usageLevel } from "../topbar/usage-format";
import { Sparkline, type ResourceSample } from "./sparkline";
import { barWidth, formatBytes, formatPercent } from "./system-format";

/** Neutral until it is close to full, so a colour always means "look at this". */
export function levelTone(percent: number | null): string {
  if (percent == null) return "text-neutral-500";
  const level = usageLevel(percent);
  return level === "critical" ? "text-danger" : level === "high" ? "text-warn" : "text-neutral-400";
}

/**
 * One resource: its name and what is left, the last two minutes, the percent,
 * and a hairline meter. `percent === null` is *unknown*: an empty meter and an
 * em-dash, which must read differently from a genuine 0%.
 */
const ResourceRow: React.FC<{
  icon: React.ReactNode;
  label: string;
  percent: number | null;
  detail: string;
  /** The full reading, for the tooltip — `detail` drops the total to fit the row. */
  detailTitle?: string;
  history: ReadonlyArray<number | null>;
  historyMax?: number;
  historyTitle: string;
}> = ({ icon, label, percent, detail, detailTitle, history, historyMax, historyTitle }) => {
  const tone = levelTone(percent);
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-3">
        <span aria-hidden className={cn("shrink-0", tone)}>
          {icon}
        </span>
        <div className="min-w-0 flex-1" title={detailTitle}>
          <p className="truncate text-ui text-neutral-100">{label}</p>
          {/* A phone wraps the detail rather than cutting it to a few characters. */}
          <p className="truncate text-xs tabular-nums text-neutral-500 max-sm:whitespace-normal max-sm:[overflow-wrap:anywhere]">{detail}</p>
        </div>
        {/* The narrowest phones give the sparkline's room to the label; the meter below still shows the level. */}
        <div className="w-20 shrink-0 max-[359px]:hidden" title={historyTitle}>
          <Sparkline values={history} max={historyMax} className={cn("h-7", tone)} />
        </div>
        <span
          className={cn(
            "w-12 shrink-0 text-right text-read font-medium tabular-nums",
            percent != null ? "text-neutral-50" : "text-neutral-500"
          )}
        >
          {formatPercent(percent)}
        </span>
      </div>
      <div className="h-[3px] w-full overflow-hidden rounded-full bg-neutral-800">
        <div
          className={cn("h-full rounded-full bg-current transition-[width] duration-500 ease-out-expo motion-reduce:transition-none", tone)}
          style={{ width: barWidth(percent) }}
        />
      </div>
    </div>
  );
};

/**
 * CPU / memory / workspaces-disk readings for the top-bar chip's popover, each
 * with the history the chip has collected. Settings → Host status has its own
 * wider cards ({@link HostResourceCards}); both read the same payload.
 */
export const SystemResourcePanel: React.FC<{
  resources: SystemResourcesResponse;
  history: readonly ResourceSample[];
}> = ({ resources, history }) => {
  const { cpu, memory, workspacesDisk: disk } = resources;
  const memUsed = Math.max(0, memory.totalBytes - memory.availableBytes);
  const diskUsed =
    disk.totalBytes == null || disk.freeBytes == null ? null : Math.max(0, disk.totalBytes - disk.freeBytes);

  return (
    <div className="space-y-4">
      <ResourceRow
        icon={<Cpu size={16} />}
        label="CPU"
        percent={cpu.percent}
        detail={`${cpu.cores} logical core${cpu.cores === 1 ? "" : "s"}`}
        history={history.map((sample) => sample.cpu)}
        historyMax={100}
        historyTitle="CPU load, last two minutes"
      />
      <ResourceRow
        icon={<MemoryStick size={16} />}
        label="Memory"
        percent={memory.totalBytes > 0 ? memory.usedPercent : null}
        detail={
          memory.totalBytes > 0
            ? `${formatBytes(memUsed)} used · ${formatBytes(memory.availableBytes)} free`
            : "Size unknown"
        }
        detailTitle={
          memory.totalBytes > 0
            ? `${formatBytes(memUsed)} used, ${formatBytes(memory.availableBytes)} available of ${formatBytes(memory.totalBytes)}`
            : undefined
        }
        history={history.map((sample) => sample.memory)}
        historyMax={100}
        historyTitle="Memory in use, last two minutes"
      />
      <ResourceRow
        icon={<HardDrive size={16} />}
        label="Workspaces disk"
        percent={disk.usedPercent}
        detail={
          disk.totalBytes == null ? "Size unknown" : `${formatBytes(diskUsed)} used · ${formatBytes(disk.freeBytes)} free`
        }
        detailTitle={
          disk.totalBytes == null
            ? `${disk.path} could not be measured`
            : `${formatBytes(diskUsed)} used, ${formatBytes(disk.freeBytes)} free of ${formatBytes(disk.totalBytes)} on ${disk.path}`
        }
        history={history.map((sample) => sample.diskIo)}
        historyTitle="Disk activity (reads + writes), last two minutes"
      />
    </div>
  );
};

/** The one "this host can't report it" line, worded the same everywhere. */
export const SystemUnsupported: React.FC<{ what: string }> = ({ what }) => (
  <p className="py-4 text-xs text-neutral-400">
    {what} is not available on this host: the daemon reads it from <code className="text-neutral-300">/proc</code>, which
    only Linux provides.
  </p>
);
