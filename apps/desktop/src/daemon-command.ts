import { randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

/** What to run as the app's own daemon, before its arguments. */
export interface DaemonCommand {
  command: string;
  args: string[];
}

/** The daemon's files in the packaged app (scripts/stage-daemon.ts puts them there). */
const BINARY = "orquester-daemon";
const BUILD_ID = "build-id";
/** Installed copies kept besides the running one: an agent host still at work may run from the last. */
const KEPT_COPIES = 1;

/**
 * An AppImage's files are gone when the app quits, but the agent host the daemon starts lives on in
 * tmux: it must run from a copy. One directory per build under `into`; `node` runs this app's Electron,
 * whose mount point changes at every start.
 */
export function installDaemon(shipped: string, into: string, electron: string): string {
  const id = fs.readFileSync(path.join(shipped, BUILD_ID), "utf8").trim();
  const installed = path.join(into, id);
  fs.mkdirSync(into, { recursive: true });
  if (!fs.existsSync(path.join(installed, BUILD_ID))) {
    const partial = path.join(into, `.${id}.${randomUUID()}`);
    fs.cpSync(shipped, partial, { recursive: true });
    fs.rmSync(installed, { recursive: true, force: true });
    fs.renameSync(partial, installed);
  }
  const quoted = `'${electron.replaceAll("'", "'\\''")}'`;
  fs.writeFileSync(path.join(installed, "node.new"), `#!/bin/sh\nELECTRON_RUN_AS_NODE=1 exec ${quoted} "$@"\n`, { mode: 0o755 });
  fs.renameSync(path.join(installed, "node.new"), path.join(installed, "node"));
  // What orders the copies: when each was last started from.
  fs.utimesSync(installed, new Date(), new Date());
  const others = fs.readdirSync(into).filter((name) => name !== id);
  const lastUsed = (name: string): number => fs.statSync(path.join(into, name)).mtimeMs;
  // A name with a dot is a copy that was cut short.
  const kept = others.filter((name) => !name.startsWith(".")).sort((a, b) => lastUsed(b) - lastUsed(a)).slice(0, KEPT_COPIES);
  for (const name of others.filter((other) => !kept.includes(other))) {
    fs.rmSync(path.join(into, name), { recursive: true, force: true });
  }
  return installed;
}

/**
 * Packaged: the Rust daemon the app ships. In a checkout: `ORQUESTER_DAEMON_BIN` (a built
 * apps/daemon-rs), else the TypeScript daemon, which needs no build.
 */
export function daemonCommand(input: {
  packaged: boolean;
  resourcesPath: string;
  repoRoot: string;
  /** Where an AppImage's daemon is copied to. */
  installDir: string;
  electron: string;
  env: NodeJS.ProcessEnv;
}): DaemonCommand {
  if (input.packaged) {
    const shipped = path.join(input.resourcesPath, "daemon");
    const dir = input.env.APPIMAGE ? installDaemon(shipped, input.installDir, input.electron) : shipped;
    return { command: path.join(dir, BINARY), args: [] };
  }
  if (input.env.ORQUESTER_DAEMON_BIN) return { command: input.env.ORQUESTER_DAEMON_BIN, args: [] };
  return {
    command: input.env.npm_node_execpath ?? "node",
    args: ["--import", "tsx", path.join(input.repoRoot, "apps", "daemon", "src", "cli.ts")]
  };
}
