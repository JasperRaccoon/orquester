import React from "react";
import { Bot, Boxes, Layers, Server, type LucideIcon } from "lucide-react";
import type { SystemProcessInfo, SystemProcessRole, SystemProcessesResponse } from "@orquester/api";
import { cn } from "../../lib/cn";
import { coreProcesses, managedTotals } from "./process-table";
import { formatBytes, formatCpu, formatDuration } from "./system-format";

export const ROLE_LABEL: Record<SystemProcessRole, string> = {
  daemon: "Daemon",
  "agent-host": "Agent host",
  tmux: "Session server"
};

export const ROLE_ICON: Record<SystemProcessRole, LucideIcon> = {
  daemon: Server,
  "agent-host": Bot,
  tmux: Layers
};

const ROLE_ABOUT: Record<SystemProcessRole, string> = {
  daemon: "Serves this app, owns sessions, files, git and workflows.",
  "agent-host": "Runs the agent CLIs behind every chat.",
  tmux: "Keeps terminal sessions alive across daemon restarts."
};

/** Null while healthy: only what the kernel says is stopped, a zombie or gone needs a word. */
function trouble(proc: SystemProcessInfo | undefined): { tone: string; label: string } | null {
  if (!proc) return { tone: "text-danger", label: "Not running" };
  if (proc.state === "zombie") return { tone: "text-danger", label: "Zombie" };
  if (proc.state === "stopped") return { tone: "text-warn", label: "Stopped" };
  return null;
}

/** Name, then CPU, memory and uptime in the same three columns on every row. */
const ROW = "grid grid-cols-[minmax(0,1fr)_3.25rem_4.25rem_4rem] items-center gap-x-2 sm:grid-cols-[minmax(0,1fr)_5rem_6rem_6rem]";
const FIGURE = "text-right text-xs tabular-nums text-neutral-300";

const Name: React.FC<{ icon: LucideIcon; bad?: boolean; name: string; about: React.ReactNode }> = ({ icon: Icon, bad, name, about }) => (
  <span className="flex min-w-0 items-center gap-3">
    <Icon size={16} aria-hidden className={cn("shrink-0", bad ? "text-danger" : "text-neutral-500")} />
    <span className="min-w-0">
      <span className="block truncate text-ui font-medium text-neutral-100">{name}</span>
      <span className="block truncate text-xs text-neutral-500">{about}</span>
    </span>
  </span>
);

/**
 * The processes Orquester cannot work without: the daemon and the agent host
 * (and the tmux server, where sessions run under one), pinned above the table
 * so no sort or filter can push them out of sight, then the footprint of
 * everything the daemon runs. A row opens that process in the table.
 */
export const OrquesterCore: React.FC<{
  snapshot: SystemProcessesResponse;
  selectedPid: number | null;
  onSelect: (pid: number) => void;
}> = ({ snapshot, selectedPid, onSelect }) => {
  const core = coreProcesses(snapshot.processes, snapshot.daemonPid);
  const totals = managedTotals(snapshot.processes);
  const now = Date.now();
  // A daemon that predates role tags (and the `managed` flag that came with
  // them) cannot name its agent host; a "Not running" row would be a lie.
  const tagsRoles = snapshot.processes.some((proc) => proc.managed !== undefined);
  const roles: SystemProcessRole[] = ["daemon"];
  if (tagsRoles) roles.push("agent-host");
  if (core.tmux) roles.push("tmux");

  return (
    <div>
      <div className={cn(ROW, "border-b border-neutral-800 pb-1.5 text-xs text-neutral-500")} aria-hidden>
        <span>Process</span>
        <span className="text-right">CPU</span>
        <span className="text-right">Memory</span>
        <span className="text-right">Uptime</span>
      </div>
      <ul className="divide-y divide-neutral-800/80">
        {roles.map((role) => {
          const proc = core[role];
          const bad = trouble(proc);
          const selected = proc !== undefined && proc.pid === selectedPid;
          return (
            <li key={role} className="py-0.5">
              <button
                type="button"
                disabled={!proc}
                onClick={() => proc && onSelect(proc.pid)}
                title={proc ? `${ROLE_ABOUT[role]} Show PID ${proc.pid} in the process list.` : ROLE_ABOUT[role]}
                className={cn(
                  ROW,
                  "-mx-2 w-[calc(100%+1rem)] rounded-md px-2 py-1.5 text-left transition-colors duration-150",
                  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
                  selected ? "bg-neutral-800" : "enabled:active:bg-neutral-800/70 can-hover:enabled:hover:bg-neutral-900"
                )}
              >
                <Name
                  icon={ROLE_ICON[role]}
                  bad={bad?.tone === "text-danger"}
                  name={ROLE_LABEL[role]}
                  about={
                    <>
                      {bad && <span className={cn("font-medium", bad.tone)}>{bad.label}</span>}
                      {bad && proc && " · "}
                      {proc && <span className="tabular-nums">PID {proc.pid}</span>}
                      <span className="hidden sm:inline"> · {ROLE_ABOUT[role]}</span>
                    </>
                  }
                />
                <span className={FIGURE}>{formatCpu(proc?.cpuPercent)}</span>
                <span className={FIGURE}>{proc ? formatBytes(proc.rssBytes) : "—"}</span>
                <span className={FIGURE}>{proc?.startedAt ? formatDuration((now - proc.startedAt) / 1000) : "—"}</span>
              </button>
            </li>
          );
        })}
        <li className={cn(ROW, "py-2")}>
          <Name icon={Boxes} name="In total" about={<>{totals.count} processes<span className="hidden sm:inline"> with sessions, agents and their children</span></>} />
          <span className={FIGURE}>{formatCpu(totals.cpuPercent)}</span>
          <span className={FIGURE}>{formatBytes(totals.rssBytes)}</span>
          <span />
        </li>
      </ul>
    </div>
  );
};
