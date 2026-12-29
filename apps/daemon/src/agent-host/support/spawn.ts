/**
 * Agent host — provider child
 * processes.
 *
 * Every child is spawned with an EXPLICIT env (see `env.ts` — never a spread
 * of `process.env`), its exit code is watched, and killing is SIGTERM then
 * SIGKILL after a grace deadline. Where the child spawns its own server the
 * whole process **group** is signalled,
 * not just the direct child.
 *
 * There is **no restart backoff, by construction**: a child that exits
 * is not respawned. The thread's session becomes `stopped`/`error` and the
 * next `sendTurn` starts a fresh one from the persisted cursor. A retry loop
 * would burn an account's rate limit against a problem — a missing binary, a
 * stale login — that only a user action fixes.
 */

import { spawn as nodeSpawn, type ChildProcess, type ChildProcessWithoutNullStreams } from "node:child_process";
import { accessSync, constants, existsSync } from "node:fs";
import { Readable, Writable } from "node:stream";

import { lifelineLaunch, releaseLifeline } from "./lifeline.ts";

/** SIGTERM, then SIGKILL after this long. */
export const DEFAULT_KILL_GRACE_MS = 2_000;

/**
 * The nice value every provider child runs at, and so every build, test run
 * and tool command it starts. The host and the daemon stay at the default, so
 * they keep answering while agent workloads saturate the box: a host
 * starved past its health probes is restarted under every live turn.
 */
const PROVIDER_CHILD_NICENESS = 10;

/**
 * `nice(1)`, where the platform has one. It sets the value before it execs the
 * provider, so every thread the provider later starts inherits it — a
 * `setpriority` after the spawn reaches only the main thread on Linux.
 */
const NICE_BIN =
  process.platform === "win32" ? null : (["/usr/bin/nice", "/bin/nice"].find((path) => existsSync(path)) ?? null);

function isExecutable(command: string): boolean {
  try {
    accessSync(command, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

/**
 * The command and args to spawn: the provider under {@link NICE_BIN}. A
 * binary that cannot be executed is spawned bare, so its failure is still a
 * `spawn-error` rather than `nice` exiting 126/127.
 */
function launchCommand(command: string, args: readonly string[]): { command: string; args: string[] } {
  if (NICE_BIN === null || !isExecutable(command)) {
    return { command, args: [...args] };
  }
  return { command: NICE_BIN, args: ["-n", String(PROVIDER_CHILD_NICENESS), command, ...args] };
}

interface SpawnProviderChildOptions {
  /** Absolute path to the resolved binary. Never a bare name or an npm shim. */
  command: string;
  args: readonly string[];
  /** The complete environment. Build it with `buildProviderEnv`. */
  env: Record<string, string>;
  cwd: string;
  /** Overrides {@link DEFAULT_KILL_GRACE_MS} for this child. */
  killGraceMs?: number;
}

export type ChildExitReason =
  | { kind: "exit"; code: number; signal: null }
  | { kind: "signal"; code: null; signal: NodeJS.Signals }
  | { kind: "spawn-error"; code: null; signal: null; error: Error };

export interface ProviderChild {
  /**
   * The recorded LOCAL pid. `undefined` when the spawn itself failed — and
   * always for a child running in a box (`box` below): a box pid means nothing
   * on this machine, so nothing may signal it or read its `/proc`.
   */
  readonly pid: number | undefined;
  readonly stdin: ChildProcessWithoutNullStreams["stdin"];
  readonly stdout: ChildProcessWithoutNullStreams["stdout"];
  readonly stderr: ChildProcessWithoutNullStreams["stderr"];
  /**
   * boxes: set when the child runs in a box (`agent-host/boxes/remote-child.ts`):
   * `kill()` goes to `orq-agent`, and the leftover-process sweep, the nice wrapper and
   * every `/proc` read skip it.
   */
  readonly box?: { readonly boxId: string; readonly procId: string };
  /**
   * Resolves exactly once with how the child ended. Never rejects — a spawn
   * failure is an outcome, not an exception, because the caller has to settle
   * the turn either way.
   */
  readonly exited: Promise<ChildExitReason>;
  /** True once {@link exited} has resolved. */
  readonly hasExited: () => boolean;
  /** The resolved exit reason, or null while the child is alive. */
  readonly exitReason: () => ChildExitReason | null;
  /**
   * SIGTERM, then SIGKILL after the grace deadline. Idempotent, and safe to
   * call after the child has already gone. Resolves once the child is really
   * gone.
   */
  readonly kill: (signal?: NodeJS.Signals) => Promise<ChildExitReason>;
}

/**
 * The three pipes of a child spawned with them. One that could not start for want of file
 * descriptors has none, only its `error`: it gets a stdin that takes everything and outputs that end.
 */
export function childPipes(child: ChildProcess): Pick<ChildProcessWithoutNullStreams, "stdin" | "stdout" | "stderr"> {
  return {
    stdin: child.stdin ?? new Writable({ write: (_chunk, _encoding, done) => done() }),
    stdout: child.stdout ?? Readable.from([]),
    stderr: child.stderr ?? Readable.from([])
  };
}

/**
 * Spawn a provider child. `stdio` is always `pipe` on all three streams:
 * stderr is **captured, not discarded**, and a stdio pipe for stdin is
 * what every one of the four protocols needs.
 */
export function spawnProviderChild(options: SpawnProviderChildOptions): ProviderChild {
  const { command, args, env, cwd, killGraceMs } = options;
  const grace = killGraceMs ?? DEFAULT_KILL_GRACE_MS;

  const launch = launchCommand(command, args);
  // The host-death lifeline (`lifeline.ts`) wraps an executable command only: one that cannot run
  // is spawned bare, so its failure stays a `spawn-error` rather than the wrapper's exit 127.
  const lifeline = isExecutable(command) ? lifelineLaunch(launch.command, launch.args, env) : null;
  const child = nodeSpawn(lifeline?.command ?? launch.command, lifeline?.args ?? launch.args, {
    cwd,
    env,
    stdio: lifeline !== null ? ["pipe", "pipe", "pipe", "pipe"] : ["pipe", "pipe", "pipe"],
    detached: process.platform !== "win32",
    // Never a shell: an arg that happens to contain a metacharacter must reach
    // the binary verbatim, and there is nothing here that needs a shell.
    shell: false,
    windowsHide: true
  });
  const { stdin, stdout, stderr } = childPipes(child);

  const pid = child.pid;
  let reason: ChildExitReason | null = null;
  let settle!: (value: ChildExitReason) => void;
  const exited = new Promise<ChildExitReason>((resolve) => {
    settle = resolve;
  });

  const finish = (next: ChildExitReason): void => {
    if (reason !== null) {
      return;
    }
    reason = next;
    settle(next);
  };

  child.once("error", (error: Error) => {
    finish({ kind: "spawn-error", code: null, signal: null, error });
  });
  // A child that is gone breaks the pipe under a write still in flight; without a listener that
  // EPIPE would end the host. The exit is reported through `exited`.
  stdin.on("error", () => undefined);
  // Ended while the host lives: its watcher goes without signalling anything.
  child.once("exit", () => releaseLifeline(child.stdio[3]));
  child.once("close", (code: number | null, signal: NodeJS.Signals | null) => {
    if (signal !== null) {
      finish({ kind: "signal", code: null, signal });
    } else {
      finish({ kind: "exit", code: code ?? 0, signal: null });
    }
  });
  // Deliberately NOT unref'd: the exit watcher above is what settles the
  // in-flight turn and closes every live task, so the host must stay
  // awake long enough to observe the exit. Every child is owned by a session
  // scope, and stopping the host closes every scope — there is no path by
  // which a forgotten child keeps the process alive.

  let killing: Promise<ChildExitReason> | null = null;

  const signalTree = (signal: NodeJS.Signals): void => {
    if (pid === undefined) {
      return;
    }
    try {
      if (process.platform !== "win32") {
        // Negative pid = the whole process group, which is what catches a
        // child that spawned its own server.
        process.kill(-pid, signal);
        return;
      }
      child.kill(signal);
    } catch {
      // ESRCH: already gone. Any other failure is equally not actionable here
      // — the exit watcher is what decides the outcome.
    }
  };

  const kill = (signal: NodeJS.Signals = "SIGTERM"): Promise<ChildExitReason> => {
    if (reason !== null) {
      return Promise.resolve(reason);
    }
    if (killing !== null) {
      return killing;
    }
    signalTree(signal);
    const timer = setTimeout(() => {
      if (reason === null) {
        signalTree("SIGKILL");
      }
    }, grace);
    timer.unref?.();
    killing = exited.finally(() => {
      clearTimeout(timer);
    });
    return killing;
  };

  return {
    pid,
    stdin,
    stdout,
    stderr,
    exited,
    hasExited: () => reason !== null,
    exitReason: () => reason,
    kill
  };
}

/**
 * The exit rule, in one place: a non-zero exit puts the session in
 * `error` and a zero exit in `stopped`; a host-initiated close is `graceful`
 * whatever the code.
 */
export function exitOutcome(
  reason: ChildExitReason,
  hostInitiated: boolean
): { status: "stopped" | "error"; exitKind: "graceful" | "error"; reason?: string } {
  if (hostInitiated) {
    return { status: "stopped", exitKind: "graceful", reason: describeExit(reason) };
  }
  if (reason.kind === "exit" && reason.code === 0) {
    return { status: "stopped", exitKind: "graceful", reason: describeExit(reason) };
  }
  return { status: "error", exitKind: "error", reason: describeExit(reason) };
}

export function describeExit(reason: ChildExitReason): string {
  switch (reason.kind) {
    case "exit":
      return `exited with code ${reason.code}`;
    case "signal":
      return `killed by ${reason.signal}`;
    case "spawn-error":
      return `failed to spawn: ${reason.error.message}`;
  }
}
