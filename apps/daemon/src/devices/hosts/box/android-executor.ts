/**
 * The {@link DeviceExecutor} of a Linux box host: the Android tooling's programs, files and `/proc`
 * reads go over the box's `BoxConnection` (exec, `fs.*`, readFile/writeFile; never SSH).
 *
 * - `exec` runs a program to completion (no shell), with stdin input, line callbacks, a timeout and
 *   an abort (SIGTERM → SIGKILL); like the local runner it resolves `-1` when the program could not
 *   start (the box link down included).
 * - `spawnDetached` starts a program with `setsid` in its own session (it outlives the exec, the box
 *   link and this daemon), output appended to a 0600 log file in the box; its pid is its group.
 * - `/proc` reads, signals and port checks are small `cat`/`kill` execs. Unlike `exec`, they and the
 *   file reads reject when the box cannot be reached, so an unreachable box never reads as "the
 *   process is gone" or "there is no such file".
 * - Downloads run `curl` in the box and check the pinned SHA-256 there (`sha256sum`).
 */

import { posix } from "node:path";
import { StringDecoder } from "node:string_decoder";

import { BOX_DISCONNECTED } from "../../../boxes/client/mux.ts";
import type { BoxConnection, BoxExecOptions } from "../../../boxes/contracts.ts";
import type { DownloadFn } from "../../toolchain/download.ts";
import { type ExecFn, type ExecOptions, type ExecResult, splitLines } from "../../android/exec.ts";
import type { DeviceExecutor } from "../../android/executor.ts";
import { parseMemAvailable, parseProcNetTcp, parseProcStat, type ProcStat, type TcpRow } from "../../android/procs.ts";

const OUTPUT_CAP = 1024 * 1024;
const KILL_GRACE_MS = 5_000;
const PROC_READ_MS = 20_000;
/** Ports the hub may take in a box. */
const HUB_PORT_MIN = 20_000;
const HUB_PORT_SPAN = 10_000;

/**
 * Start `$@` in its own session with output appended to `$1` (0600); prints its pid once the child
 * leads its session (≤ 2 s): until `setsid` ran it is in this exec's process group, which orq-agent
 * hangs up when the exec's channel closes or the link drops. Constant text.
 */
export const DETACH_SCRIPT = `log=$1; shift
umask 077
mkdir -p "$(dirname "$log")"
setsid "$@" >> "$log" 2>&1 < /dev/null &
pid=$!
i=0
while [ "$i" -lt 100 ] && kill -0 "$pid" 2> /dev/null && [ "$(awk '{ sub(/^.*\\) /, ""); print $4 }' "/proc/$pid/stat" 2> /dev/null)" != "$pid" ]; do
  sleep 0.02
  i=$((i + 1))
done
echo "$pid"
`;

/** `curl` a pinned file to `$2` unless it is already there with SHA-256 `$3`. Constant text. */
export const DOWNLOAD_SCRIPT = `set -eu
url=$1; dest=$2; sha=$3
mkdir -p "$(dirname "$dest")"
if [ -f "$dest" ] && printf '%s  %s\\n' "$sha" "$dest" | sha256sum -c --status - 2> /dev/null; then exit 0; fi
curl -fsSL --retry 3 -o "$dest.part" "$url"
if ! printf '%s  %s\\n' "$sha" "$dest.part" | sha256sum -c --status -; then rm -f "$dest.part"; echo "the download of $url did not match its pinned checksum" >&2; exit 1; fi
mv "$dest.part" "$dest"
`;

function cap(text: string): string {
  return text.length > OUTPUT_CAP ? text.slice(text.length - OUTPUT_CAP) : text;
}

function linkError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** The executor of the box behind `link` (the connection object stays valid across reconnects). */
export function boxExecutor(link: () => BoxConnection): DeviceExecutor {
  const exec: ExecFn = (command, args, options = {}) => runInBox(link, command, args, options);

  /** A small read-only command whose failure to run (the box unreachable) rejects; so does one a signal ended: a link lost while it runs reads as SIGHUP. */
  const read = async (command: string, args: string[]): Promise<ExecResult> => {
    const connection = link();
    if (!connection.connected) throw new Error(`the box ${connection.boxId} is not connected`);
    const result = await runInBox(link, command, args, { timeoutMs: PROC_READ_MS });
    if (result.exitCode === -1 || result.exitCode >= 128 || result.timedOut) throw new Error(`reading the box failed: ${result.stderr.trim() || "no answer"}`);
    return result;
  };

  const tcpRows = async (): Promise<TcpRow[]> => parseProcNetTcp((await read("/bin/sh", ["-c", "cat /proc/net/tcp /proc/net/tcp6 2> /dev/null; true"])).stdout);

  const kill = async (target: string, signal: NodeJS.Signals): Promise<boolean> =>
    (await read("/bin/sh", ["-c", 'kill -s "$1" -- "$2" 2> /dev/null', "orq-kill", signal.replace(/^SIG/, ""), target])).exitCode === 0;

  return {
    get where() {
      return `box:${link().boxId}`;
    },
    exec,

    async spawnDetached(command, args, options) {
      const result = await runInBox(link, "/bin/sh", ["-c", DETACH_SCRIPT, "orq-detach", options.logPath, command, ...args], {
        env: options.env,
        cwd: options.cwd ?? options.env.HOME,
        timeoutMs: PROC_READ_MS
      });
      const pid = Number(result.stdout.trim().split("\n").at(-1));
      if (result.exitCode !== 0 || !Number.isInteger(pid) || pid <= 1) throw new Error(`${posix.basename(command)} did not start in the box: ${result.stderr.trim() || `exit ${result.exitCode}`}`);
      return pid;
    },

    async readText(path) {
      try {
        const stream = await link().readFile(path, { length: 4 * 1024 * 1024 });
        let text = "";
        for await (const chunk of stream) text += typeof chunk === "string" ? chunk : (chunk as Buffer).toString("utf8");
        return text;
      } catch (error) {
        // The link may be back already: its loss is no answer about the file.
        if ((error as { code?: unknown }).code === BOX_DISCONNECTED || !link().connected) throw error;
        return null;
      }
    },

    async writeText(path, text, options = {}) {
      await link().writeFile(path, text, { mkdirs: true, ...(options.mode !== undefined ? { mode: options.mode } : {}) });
    },

    async exists(path) {
      return (await link().request("fs.stat", { path })) !== null;
    },

    async mkdir(path, options = {}) {
      await link().request("fs.mkdir", { path, recursive: true, ...(options.mode !== undefined ? { mode: options.mode } : {}) });
    },

    async remove(path) {
      await link().request("fs.rm", { path, recursive: true, force: true });
    },

    async rename(from, to) {
      await link().request("fs.rename", { from, to });
    },

    async list(path) {
      try {
        return (await link().request("fs.readdir", { path })).map((entry) => entry.name);
      } catch (error) {
        if (!link().connected) throw new Error(linkError(error));
        return [];
      }
    },

    async procStat(pid) {
      if (!Number.isInteger(pid) || pid <= 0) return null;
      const result = await read("cat", [`/proc/${pid}/stat`]);
      return result.exitCode === 0 ? parseProcStat(result.stdout.trim()) : null;
    },

    async procStats() {
      const result = await read("/bin/sh", ["-c", "cat /proc/[0-9]*/stat 2> /dev/null; true"]);
      return result.stdout
        .split("\n")
        .map((line) => parseProcStat(line.trim()))
        .filter((stat): stat is ProcStat => stat !== null && stat.state !== "Z");
    },

    async environ(pid) {
      const result = await read("cat", [`/proc/${pid}/environ`]);
      if (result.exitCode !== 0) return null;
      const env = new Map<string, string>();
      for (const entry of result.stdout.split("\0")) {
        const at = entry.indexOf("=");
        if (at > 0) env.set(entry.slice(0, at), entry.slice(at + 1));
      }
      return env;
    },

    async cmdline(pid) {
      const result = await read("cat", [`/proc/${pid}/cmdline`]);
      return result.exitCode === 0 ? result.stdout.split("\0").filter(Boolean) : [];
    },

    async signal(pgid, pid, signal) {
      if (pgid !== null && pgid > 1 && (await kill(`-${pgid}`, signal))) return true;
      return pid > 1 ? kill(String(pid), signal) : false;
    },

    tcpRows,

    async isPortFree(port) {
      return !(await listening(tcpRows)).has(port);
    },

    pickFreePort: () => pickHubPort(tcpRows, "no free port in the box"),

    async memAvailable() {
      return parseMemAvailable((await read("cat", ["/proc/meminfo"])).stdout);
    },

    download: scriptDownload(exec, DOWNLOAD_SCRIPT, "in the box")
  };
}

/** The ports something listens on. */
export async function listening(tcpRows: () => Promise<TcpRow[]>): Promise<Set<number>> {
  return new Set((await tcpRows()).filter((row) => row.state === "0A").map((row) => row.localPort));
}

/** A hub port nothing listens on; rejects with `none`. */
export async function pickHubPort(tcpRows: () => Promise<TcpRow[]>, none: string): Promise<number> {
  const taken = await listening(tcpRows);
  for (let tries = 0; tries < 200; tries++) {
    const port = HUB_PORT_MIN + Math.floor(Math.random() * HUB_PORT_SPAN);
    if (!taken.has(port)) return port;
  }
  throw new Error(none);
}

/** A {@link DownloadFn} that runs `script` with the url, the destination and the SHA-256; `place` ("in the box") is for its error. */
export function scriptDownload(exec: ExecFn, script: string, place: string): DownloadFn {
  return async (file, dest, options) => {
    const result = await exec("/bin/sh", ["-c", script, "orq-download", file.url, dest, file.sha256], { signal: options.signal, timeoutMs: 30 * 60_000 });
    options.signal.throwIfAborted();
    if (result.exitCode !== 0) throw new Error(`Downloading ${file.url} ${place} failed: ${result.stderr.trim().split("\n").at(-1) || `exit ${result.exitCode}`}`);
    if (file.size) options.onProgress?.(file.size, file.size);
  };
}

/** Run one program in the box to completion; resolves like the local runner (`-1`: it did not start). */
async function runInBox(link: () => BoxConnection, command: string, args: readonly string[], options: ExecOptions): Promise<ExecResult> {
  const env: Record<string, string> = {};
  for (const [key, value] of Object.entries(options.env ?? {})) if (value !== undefined) env[key] = value;
  const { exit, errorCode: _, ...output } = await runBoxProcess(link, { command, args: [...args], ...(options.env ? { env } : {}), ...(options.cwd ? { cwd: options.cwd } : {}) }, options);
  return { exitCode: exit.code ?? (exit.signal ? 128 + (exit.signal === "SIGKILL" ? 9 : exit.signal === "SIGTERM" ? 15 : 0) : -1), ...output };
}

/** How a program of {@link runBoxProcess} ended. */
export interface BoxEnd {
  exit: { code: number | null; signal: NodeJS.Signals | null };
  stdout: string;
  stderr: string;
  timedOut?: true;
  /** The code of the error the box refused it with. */
  errorCode?: string;
}

/**
 * Run `spec` in the box to its end: SIGTERM at the timeout or abort, SIGKILL after a grace; the last
 * 1 MiB of each stream is kept. It never rejects: exit code `-1` is a program that did not start.
 */
export function runBoxProcess(link: () => BoxConnection, spec: BoxExecOptions, options: Pick<ExecOptions, "input" | "onLine" | "signal" | "timeoutMs">): Promise<BoxEnd> {
  return new Promise((resolve) => {
    const notStarted = (stderr: string) => resolve({ exit: { code: -1, signal: null }, stdout: "", stderr });
    if (options.signal?.aborted) return notStarted("aborted");
    let proc;
    try {
      proc = link().exec(spec);
    } catch (error) {
      return notStarted(linkError(error));
    }
    let stdout = "";
    let stderr = "";
    let pendingOut = "";
    let pendingErr = "";
    let timedOut = false;
    let settled = false;
    let open = 2;
    let exit: { code: number | null; signal: NodeJS.Signals | null } | null = null;
    let errorCode: string | undefined;
    let killTimer: ReturnType<typeof setTimeout> | null = null;

    const terminate = () => {
      if (exit) return;
      proc.kill("SIGTERM");
      killTimer ??= setTimeout(() => proc.kill("SIGKILL"), KILL_GRACE_MS);
      killTimer.unref?.();
    };
    const timer = options.timeoutMs !== undefined ? setTimeout(() => ((timedOut = true), terminate()), options.timeoutMs) : null;
    timer?.unref?.();
    const onAbort = () => terminate();
    options.signal?.addEventListener("abort", onAbort, { once: true });

    const finish = () => {
      if (settled || open > 0 || !exit) return;
      settled = true;
      if (timer) clearTimeout(timer);
      if (killTimer) clearTimeout(killTimer);
      options.signal?.removeEventListener("abort", onAbort);
      if (options.onLine) for (const rest of [pendingOut, pendingErr]) if (rest.trim()) options.onLine(rest.trim());
      resolve({ exit, stdout, stderr, ...(timedOut ? { timedOut } : {}), ...(errorCode ? { errorCode } : {}) });
    };
    const collect = (stream: NodeJS.ReadableStream, which: "out" | "err") => {
      const decoder = new StringDecoder("utf8");
      let ended = false;
      const end = () => {
        if (ended) return;
        ended = true;
        open -= 1;
        finish();
      };
      stream.once("end", end);
      stream.once("close", end);
      stream.once("error", end);
      stream.on("data", (chunk: Buffer | string) => {
        const text = typeof chunk === "string" ? chunk : decoder.write(chunk);
        if (which === "out") {
          stdout = cap(stdout + text);
          if (options.onLine) pendingOut = splitLines(pendingOut + text, options.onLine);
        } else {
          stderr = cap(stderr + text);
          if (options.onLine) pendingErr = splitLines(pendingErr + text, options.onLine);
        }
      });
    };
    collect(proc.stdout, "out");
    collect(proc.stderr, "err");
    proc.stdin.on("error", () => undefined);
    if (options.input !== undefined) proc.stdin.end(options.input);
    else proc.stdin.end();
    proc.once("error", (error: Error & { code?: unknown }) => {
      exit = { code: -1, signal: null };
      if (typeof error.code === "string") errorCode = error.code;
      stderr = stderr || error.message;
      open = 0;
      finish();
    });
    proc.once("exit", (code, signal) => {
      exit = { code, signal };
      finish();
    });
  });
}
