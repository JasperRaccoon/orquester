import type { SystemProcessInfo, SystemProcessesResponse, SystemResourcesResponse } from "@orquester/api";
import { ROLE_LABEL } from "./OrquesterCore";
import { coreProcesses } from "./process-table";
import { formatBytes, formatDuration, formatPercent } from "./system-format";

/**
 * What on the host needs a person, worst first: the page leads with these and
 * shows nothing when there is none. Pure, so the thresholds are testable.
 */
export interface HostProblem {
  id: string;
  tone: "warn" | "danger";
  title: string;
  detail: string;
  /** Where to look: a process to open in the table, or the storage tab. */
  target?: { pid: number } | { tab: "storage" };
}

/** A process this long at a whole core is worth a look; a build is over sooner. */
const RUNAWAY_MS = 120_000;
/** Whole-host load only counts once this many readings in a row agree (15 s at the 3 s poll). */
const SUSTAINED_READINGS = 5;

/** Pid → since when every reading had it on (nearly) a whole core. */
export type BusySince = ReadonlyMap<number, number>;

/** The busy marks after one more snapshot: a process that dipped below a core starts over. */
export function trackBusy(previous: BusySince, processes: readonly SystemProcessInfo[], cores: number, now: number): BusySince {
  const wholeCore = (100 / Math.max(1, cores)) * 0.9;
  const next = new Map<number, number>();
  for (const proc of processes) {
    if ((proc.cpuPercent ?? 0) >= wholeCore) next.set(proc.pid, previous.get(proc.pid) ?? now);
  }
  return next;
}

/** Orquester's own processes go by what they do here; their kernel names ("MainThread") say nothing. */
const nameOf = (proc: SystemProcessInfo): string => (proc.role ? `the ${ROLE_LABEL[proc.role].toLowerCase()}` : proc.name);

const capitalized = (text: string): string => text.charAt(0).toUpperCase() + text.slice(1);

function biggest(processes: readonly SystemProcessInfo[], of: (proc: SystemProcessInfo) => number): SystemProcessInfo | undefined {
  return processes.reduce<SystemProcessInfo | undefined>((top, proc) => (!top || of(proc) > of(top) ? proc : top), undefined);
}

export function hostProblems(input: {
  resources: SystemResourcesResponse | null;
  processes: SystemProcessesResponse | null;
  /** The last CPU readings, oldest first. */
  cpuHistory: readonly number[];
  busySince: BusySince;
  now: number;
}): HostProblem[] {
  const { resources, processes, cpuHistory, busySince, now } = input;
  const list = processes?.processes ?? [];
  const problems: HostProblem[] = [];

  if (processes) {
    const core = coreProcesses(list, processes.daemonPid);
    // A daemon that predates role tags cannot name its agent host: say nothing then.
    if (!core["agent-host"] && list.some((proc) => proc.managed !== undefined)) {
      problems.push({
        id: "agent-host",
        tone: "danger",
        title: "The agent host is not running",
        detail: "Agent chats can't work until it is back. Orquester starts it again on its own."
      });
    }
    for (const role of ["daemon", "agent-host", "tmux"] as const) {
      const proc = core[role];
      if (proc?.state !== "stopped" && proc?.state !== "zombie") continue;
      problems.push({
        id: `state-${role}`,
        tone: "danger",
        title: `The ${ROLE_LABEL[role].toLowerCase()} is ${proc.state === "zombie" ? "a zombie" : "stopped"}`,
        detail: `PID ${proc.pid}. Orquester needs this process.`,
        target: { pid: proc.pid }
      });
    }
  }

  const disk = resources?.workspacesDisk;
  if (disk?.usedPercent != null && disk.usedPercent >= 90) {
    problems.push({
      id: "disk",
      tone: "danger", // the same level at which its meter turns red
      title: `The workspaces disk is ${formatPercent(disk.usedPercent)} full`,
      detail: `${formatBytes(disk.freeBytes)} free of ${formatBytes(disk.totalBytes)}.`,
      target: { tab: "storage" }
    });
  }

  const memory = resources?.memory;
  if (memory && memory.totalBytes > 0 && memory.usedPercent >= 90) {
    const top = biggest(list, (proc) => proc.rssBytes);
    problems.push({
      id: "memory",
      tone: "danger", // the same level at which its meter turns red
      title: `Memory is ${formatPercent(memory.usedPercent)} full`,
      detail: `${formatBytes(memory.availableBytes)} available.${top ? ` Largest process: ${nameOf(top)}, ${formatBytes(top.rssBytes)}.` : ""}`,
      target: top && { pid: top.pid }
    });
  }

  const recent = cpuHistory.slice(-SUSTAINED_READINGS);
  if (recent.length === SUSTAINED_READINGS && recent.every((value) => value >= 90)) {
    const top = biggest(list, (proc) => proc.cpuPercent ?? 0);
    problems.push({
      id: "cpu",
      tone: "warn",
      title: `The CPU is at ${formatPercent(recent[recent.length - 1])}`,
      detail: top ? `Busiest process: ${nameOf(top)}, ${formatPercent(top.cpuPercent)} of the machine.` : "Every core is busy.",
      target: top && { pid: top.pid }
    });
  }

  for (const proc of list) {
    const since = busySince.get(proc.pid);
    if (since === undefined || now - since < RUNAWAY_MS) continue;
    problems.push({
      id: `busy-${proc.pid}`,
      tone: "warn",
      title: `${proc.role ? capitalized(nameOf(proc)) : proc.name} has kept a CPU core busy for ${formatDuration((now - since) / 1000)}`,
      detail: `PID ${proc.pid}, ${formatPercent(proc.cpuPercent)} of the machine.`,
      target: { pid: proc.pid }
    });
  }

  return problems.sort((a, b) => Number(b.tone === "danger") - Number(a.tone === "danger"));
}
