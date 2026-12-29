// What the desktop integration tests share: whether this host can run them, waiting for a manager's desktop, and
// finding and ending the detached processes (Xvnc, its apps) they start.

import type { ChildProcess } from "node:child_process";
import { readFile, readdir } from "node:fs/promises";
import type { DesktopSummary } from "@orquester/api";
import { tmuxAvailable, tmuxVersionOk } from "../tmux.ts";
import { resolveTool } from "./host-status.ts";
import type { DesktopManager } from "./manager.ts";

/** Why this host cannot run a desktop and `apps`, or null. */
export function desktopSkipReason(...apps: string[]): string | null {
  const missing = ["Xvnc", "openbox", "dbus-daemon", "tmux", ...apps].filter((tool) => resolveTool(tool) === null);
  if (missing.length > 0) return `missing ${missing.join(", ")}`;
  return !tmuxAvailable() || !tmuxVersionOk() ? "tmux ≥ 3.2 unavailable" : null;
}

/** Resolve with the first `event` payload matching `predicate`, or reject after `timeoutMs`. */
export function nextEvent<T>(
  manager: DesktopManager,
  event: "updated" | "windows",
  predicate: (payload: T) => boolean,
  timeoutMs: number
): Promise<T> {
  return new Promise((resolve, reject) => {
    const listener = (payload: T) => {
      if (!predicate(payload)) return;
      clearTimeout(timer);
      manager.off(event, listener as never);
      resolve(payload);
    };
    const timer = setTimeout(() => {
      manager.off(event, listener as never);
      const last = manager.list().map((d) => ({ status: d.status, box: d.box, apps: d.apps.map((a) => a.status) }));
      reject(new Error(`timed out waiting for ${event} last: ${JSON.stringify(last)}`));
    }, timeoutMs);
    manager.on(event, listener as never);
  });
}

/** The desktop's summary once `predicate` holds: checked now, then on every update. */
export async function untilDesktop(manager: DesktopManager, id: string, predicate: (summary: DesktopSummary) => boolean): Promise<DesktopSummary> {
  const current = manager.get(id);
  if (current && predicate(current)) return current;
  return nextEvent<DesktopSummary>(manager, "updated", (summary) => summary.id === id && predicate(summary), 20_000).catch((error: Error) => {
    throw new Error(`${error.message} — waiting for ${predicate}`);
  });
}

/** Live (non-zombie) processes whose process group is in `pgids`, from /proc. */
export async function liveMembers(pgids: Set<number>): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await readdir("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    const stat = await readFile(`/proc/${entry}/stat`, "utf8").catch(() => "");
    const close = stat.lastIndexOf(")");
    if (close < 0) continue;
    const [state, , pgrp] = stat.slice(close + 2).split(" ");
    if (pgids.has(Number(pgrp)) && state !== "Z") found.push(`${entry} ${stat.slice(0, close + 1)} ${state}`);
  }
  return found;
}

/** The child's exit code, once it has exited. */
export function exited(child: ChildProcess): Promise<number | null> {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve(child.exitCode);
  return new Promise((resolve) => child.once("exit", (code) => resolve(code)));
}

/** Terminate a detached child's whole process group and wait for the child itself to exit. */
export async function killGroup(child: ChildProcess | undefined, signal: NodeJS.Signals = "SIGTERM"): Promise<void> {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const done = exited(child);
  try {
    process.kill(-child.pid, signal);
  } catch {
    return;
  }
  const timer = setTimeout(() => {
    try {
      process.kill(-child.pid!, "SIGKILL");
    } catch {
      // already gone
    }
  }, 5_000);
  await done;
  clearTimeout(timer);
}
