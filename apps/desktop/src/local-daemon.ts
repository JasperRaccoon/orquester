import { spawn } from "node:child_process";
import http from "node:http";

/**
 * The app's own daemon: a program of its own (packaged: the Rust daemon, see scripts/stage-daemon.ts),
 * talked to over its socket like one that was already running.
 */
export interface LocalDaemon {
  /** Stop it as systemd would; resolves once the process is gone. */
  stop(): Promise<void>;
}

export interface LocalDaemonOptions {
  command: string;
  args: string[];
  cwd: string;
  env: NodeJS.ProcessEnv;
  socketPath: string;
  /** It ended without `stop()`, after it was up. `reason` is for the user. */
  onExit: (reason: string) => void;
  startTimeoutMs?: number;
  /** How long `stop()` waits before it kills the process (the daemon itself gives up after 3 s). */
  stopTimeoutMs?: number;
}

const STDERR_TAIL = 2000;

/** Whether a daemon answers on the socket. */
export function daemonAnswers(socketPath: string): Promise<boolean> {
  return new Promise((resolve) => {
    const req = http.request({ socketPath, path: "/api/config/daemon", method: "GET" }, (res) => {
      res.resume();
      resolve(res.statusCode !== undefined && res.statusCode >= 200 && res.statusCode < 300);
    });
    req.on("error", () => resolve(false));
    req.end();
  });
}

/** Start the daemon and wait until it answers; rejects, with the end of its stderr, when it does not. */
export async function startLocalDaemon(options: LocalDaemonOptions): Promise<LocalDaemon> {
  const child = spawn(options.command, options.args, {
    cwd: options.cwd,
    env: options.env,
    // stdin stays open for as long as this app lives: `--exit-with-stdin` ends the daemon with it, however it ends.
    stdio: ["pipe", "inherit", "pipe"],
    // Its own group: a Ctrl-C in the terminal the app runs in is the app's, which then stops the daemon.
    detached: true
  });
  child.stdin.on("error", () => {});
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (text: string) => {
    process.stderr.write(text);
    stderr = (stderr + text).slice(-STDERR_TAIL);
  });

  let gone = false;
  let stopping = false;
  // `exit`, not `close`: a session the daemon leaves running may hold its stderr open.
  const ended = new Promise<string>((resolve) => {
    child.once("error", (error) => {
      gone = true;
      resolve(error.message);
    });
    child.once("exit", (code, signal) => {
      gone = true;
      // What it said last may still be on its way.
      setTimeout(() => resolve(`it ended with ${signal ?? `code ${code}`}${stderr.trim() ? `:\n\n${stderr.trim()}` : ""}`), 100);
    });
  });

  const deadline = Date.now() + (options.startTimeoutMs ?? 60_000);
  while (!gone && !(await daemonAnswers(options.socketPath))) {
    if (Date.now() > deadline) {
      stopping = true;
      child.kill("SIGKILL");
      throw new Error("The Orquester daemon did not start: it does not answer on its socket.");
    }
    await Promise.race([ended, new Promise((resolve) => setTimeout(resolve, 50))]);
  }
  if (gone) throw new Error(`The Orquester daemon did not start: ${await ended}`);

  void ended.then((reason) => {
    if (!stopping) options.onExit(reason);
  });
  return {
    async stop() {
      stopping = true;
      if (gone) return;
      child.kill("SIGTERM");
      const force = setTimeout(() => child.kill("SIGKILL"), options.stopTimeoutMs ?? 5_000);
      await ended;
      clearTimeout(force);
    }
  };
}
