// Starting and stopping. A process is stopped only when this harness recorded it: the daemon's own
// child handle, the private tmux server through its own socket, and the pids the guard library
// wrote down for this run (pid AND start tick must both match). Never by name.
import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

export function startTick(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
    return fields[0] === "Z" ? null : fields[19];
  } catch {
    return null;
  }
}

/** The recorded processes of one world that still run. */
export function livingPids(root) {
  const file = join(root, "pids");
  if (!existsSync(file)) return [];
  const seen = new Set();
  for (const line of readFileSync(file, "utf8").split("\n")) {
    const [pid, tick] = line.split(" ");
    if (pid && tick && !seen.has(pid) && startTick(pid) === tick) seen.add(pid);
  }
  return [...seen].map(Number);
}

/** The given pids and everything below them. */
function childrenOf(pids) {
  const wanted = new Set(pids);
  const parents = new Map();
  for (const name of readdirSync("/proc")) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, "utf8");
      parents.set(Number(name), Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]));
    } catch { /* gone */ }
  }
  for (let grew = true; grew; ) {
    grew = false;
    for (const [pid, parent] of parents) if (wanted.has(parent) && !wanted.has(pid)) grew = !!wanted.add(pid);
  }
  return [...wanted];
}

export const descendantsOf = (pid) => childrenOf([pid]).filter((other) => other !== pid);

const signal = (pid, name) => {
  try { process.kill(pid, name); } catch { /* gone */ }
};

/** Stops everything one world started. Synchronous, so it also runs on Ctrl-C and on a crash. */
export function reapWorld(root) {
  const daemonDir = join(root, "app", "daemon");
  const sockets = existsSync(daemonDir) ? readdirSync(daemonDir).filter((name) => /tmux.*\.sock$/.test(name)) : [];
  for (const name of sockets) {
    try {
      execFileSync("/usr/bin/tmux", ["-S", join(daemonDir, name), "kill-server"], { stdio: "ignore", env: { HOME: root, PATH: "/usr/bin:/bin" } });
    } catch { /* no server on it */ }
  }
  let alive = childrenOf(livingPids(root)).filter((pid) => pid !== process.pid);
  if (alive.length === 0) return [];
  const reaped = alive.map((pid) => {
    try { return `${pid} ${readFileSync(`/proc/${pid}/cmdline`, "utf8").replace(/\0/g, " ").slice(0, 160)}`; } catch { return String(pid); }
  });
  for (const pid of alive) signal(pid, "SIGTERM");
  for (let i = 0; i < 40 && alive.length > 0; i++) {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);
    alive = alive.filter((pid) => startTick(pid) !== null);
  }
  for (const pid of [...new Set([...alive, ...childrenOf(livingPids(root))])]) if (pid !== process.pid) signal(pid, "SIGKILL");
  return reaped;
}

const READY = /^\[boot\] ready in /m;

/** One running daemon. `ready` resolves on the daemon's own "[boot] ready" line. */
export class DaemonProcess {
  constructor(argv, { env, cwd }) {
    this.output = "";
    this.child = spawn(argv[0], argv.slice(1), { env, cwd, stdio: ["ignore", "pipe", "pipe"] });
    this.exited = new Promise((resolve) => this.child.once("exit", (code, sig) => resolve({ code, signal: sig })));
    this.spawnFailed = new Promise((_, reject) => this.child.once("error", reject));
    this.spawnFailed.catch(() => undefined);
    this.waiters = new Set();
    for (const stream of [this.child.stdout, this.child.stderr]) {
      stream.setEncoding("utf8");
      stream.on("data", (text) => {
        this.output += text;
        for (const check of this.waiters) check();
      });
    }
  }

  get pid() { return this.child.pid; }

  /** Resolves once the daemon has printed `pattern`; rejects when it exits first. */
  printed(pattern, timeoutMs = 90_000) {
    return new Promise((resolve, reject) => {
      const done = (finish, value) => { clearTimeout(timer); this.waiters.delete(check); finish(value); };
      const check = () => { if (pattern.test(this.output)) done(resolve); };
      const fail = (why) => done(reject, new Error(`${why}; its output ended with:\n${this.output.slice(-3000)}`));
      const timer = setTimeout(() => fail(`the daemon did not print ${pattern} in ${timeoutMs} ms`), timeoutMs);
      this.waiters.add(check);
      this.exited.then((end) => fail(`the daemon exited (${JSON.stringify(end)}) before printing ${pattern}`));
      this.spawnFailed.catch((error) => fail(`the daemon could not start: ${error.message}`));
      check();
    });
  }

  ready() { return this.printed(READY); }

  /** SIGTERM to the recorded pid, then SIGKILL after 15 s. */
  async stop(name = "SIGTERM") {
    if (this.child.exitCode !== null || this.child.signalCode !== null) return this.exited;
    this.child.kill(name);
    const timer = setTimeout(() => { this.forced = true; this.child.kill("SIGKILL"); }, 15_000);
    const end = await this.exited;
    clearTimeout(timer);
    return this.forced ? { ...end, forced: true } : end;
  }
}
