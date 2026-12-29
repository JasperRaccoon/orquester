/**
 * Test doubles for the box seams (`contracts.ts`).
 *
 * {@link localBoxConnection} is a `BoxConnection` whose "box" is this machine:
 * exec runs a local child process, the fs methods use node:fs, TCP opens a
 * local socket. Modules that consume a `BoxConnection` (fs and git routing,
 * agent spawning, sync, tooling) test against it without a real box or
 * `orq-agent`. It does not model disconnects except through `setConnected`.
 */

import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import { createReadStream, createWriteStream, type FSWatcher, watch as fsWatch } from "node:fs";
import { chmod, link, lstat, mkdir, readdir, realpath, rename, rm, stat, symlink } from "node:fs/promises";
import { createConnection, createServer, type AddressInfo, type Socket } from "node:net";
import { arch as osArch, cpus, homedir, hostname, platform, totalmem, userInfo } from "node:os";
import { dirname, join } from "node:path";
import { PassThrough, Readable, type Duplex } from "node:stream";
import { pipeline } from "node:stream/promises";

import {
  BOX_NICS_EVENT,
  parseBoxNics,
  type BoxAgentCapability,
  type BoxChannelSpec,
  type BoxDetachedProcInfo,
  type BoxFsDirEntry,
  type BoxFsStat,
  type BoxHostToBoxMethods,
  type BoxMethodName,
  type BoxMethodParams,
  type BoxMethodResult,
  type BoxNic,
  type BoxPathMap,
  type BoxSysInfo
} from "@orquester/api";

import type { BoxConnection, BoxExecOptions, BoxHostForward, BoxProcess, BoxRequestOptions } from "./contracts.ts";

export function localSysInfo(overrides: Partial<BoxSysInfo> = {}): BoxSysInfo {
  const os = platform() === "win32" ? "win32" : platform() === "darwin" ? "darwin" : "linux";
  return {
    os,
    arch: osArch() === "arm64" ? "arm64" : "x64",
    libc: os === "linux" ? "glibc" : null,
    hostname: hostname(),
    osRelease: "test",
    user: userInfo().username,
    isRoot: process.getuid?.() === 0,
    canElevate: false,
    home: homedir(),
    shell: process.env.SHELL ?? "/bin/sh",
    tmux: false,
    docker: false,
    cpus: cpus().length,
    memBytes: totalmem(),
    gpus: [],
    agentPath: process.execPath,
    dataDir: "/tmp",
    container: false,
    ...overrides
  };
}

function kindOf(stats: { isFile(): boolean; isDirectory(): boolean; isSymbolicLink(): boolean }): BoxFsStat["kind"] {
  if (stats.isSymbolicLink()) return "symlink";
  if (stats.isDirectory()) return "dir";
  if (stats.isFile()) return "file";
  return "other";
}

class LocalBoxProcess extends EventEmitter implements BoxProcess {
  readonly stdin;
  readonly stdout;
  readonly stderr;
  readonly procId: string | null;
  private readonly child;

  constructor(options: BoxExecOptions) {
    super();
    const env = { ...process.env, ...(options.env ?? {}) };
    for (const key of options.envUnset ?? []) delete env[key];
    this.child = spawn(options.command, options.args ?? [], {
      cwd: options.cwd,
      env,
      shell: options.shell === true,
      stdio: ["pipe", "pipe", "pipe"],
      signal: options.signal
    });
    this.stdin = this.child.stdin;
    this.stdout = this.child.stdout;
    this.stderr = this.child.stderr;
    this.procId = options.detach?.procId ?? null;
    this.child.on("spawn", () => this.emit("spawn"));
    this.child.on("error", (error) => this.emit("error", error));
    this.child.on("exit", (code, signal) => this.emit("exit", code, signal));
  }

  get pid(): number | null {
    return this.child.pid ?? null;
  }
  get exitCode(): number | null {
    return this.child.exitCode;
  }
  get signalCode(): NodeJS.Signals | null {
    return this.child.signalCode;
  }
  get killed(): boolean {
    return this.child.killed;
  }
  kill(signal: NodeJS.Signals = "SIGTERM"): boolean {
    if (this.child.exitCode !== null || this.child.signalCode !== null) return false;
    return this.child.kill(signal);
  }
  resize(): void {
    // No PTY in the local double.
  }
}

/** A process without a program: a test writes its output, sets its pid and exit code and emits its events. `kill` does nothing. */
export class ScriptedProcess extends EventEmitter implements BoxProcess {
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  exitCode: number | null = null;
  readonly signalCode = null;
  readonly killed = false;
  constructor(
    public pid: number | null = null,
    readonly procId: string | null = null
  ) {
    super();
  }
  kill(): boolean {
    return false;
  }
  resize(): void {}
}

export interface LocalBoxConnectionOptions {
  boxId?: string;
  sys?: Partial<BoxSysInfo>;
  paths?: BoxPathMap;
  /**
   * `fs.watch` watches for real (node:fs) and emits `fs.change` events, as
   * `orq-agent` does; `setConnected(false)` ends every watch, as a dropped link
   * does. Off by default: `fs.watch` is then a no-op.
   */
  watch?: boolean;
  /** `setConnected(false)` destroys every open `openChannel` stream, as a dropped link does. */
  dropChannelsOnDisconnect?: boolean;
  /** The hello's capabilities (`ssh-server`, …). Default: none. */
  capabilities?: BoxAgentCapability[];
  /** The hello's `sshHostKey`. */
  sshHostKey?: string;
  /** With `ssh-server`: an `ssh` channel connects to this local TCP port (a stand-in for the built-in server). */
  sshServerPort?: number;
  /** The hello's NIC report; `emitEvent("sys.nics", …)` replaces it, as the hub's connection does. Default: not reported. */
  nics?: BoxNic[];
}

export interface LocalBoxConnection extends BoxConnection {
  setConnected(connected: boolean): void;
  emitEvent(name: string, data: unknown): void;
  /** Every request made, in order (method + params), for assertions. */
  readonly calls: { method: string; params: unknown }[];
}

export function localBoxConnection(options: LocalBoxConnectionOptions = {}): LocalBoxConnection {
  const events = new EventEmitter();
  const status = new EventEmitter();
  let connected = true;
  let nics: readonly BoxNic[] | null = options.nics ?? null;
  const calls: { method: string; params: unknown }[] = [];
  const sys = localSysInfo(options.sys);
  const watchers = new Map<string, FSWatcher>();
  const channels = new Set<Duplex>();
  const stopWatch = (watchId: string): void => {
    watchers.get(watchId)?.close();
    watchers.delete(watchId);
  };

  const handlers: { [K in BoxMethodName<BoxHostToBoxMethods>]?: (params: BoxMethodParams<BoxHostToBoxMethods, K>) => Promise<BoxMethodResult<BoxHostToBoxMethods, K>> } = {
    "fs.stat": async ({ path, followSymlinks }) => {
      try {
        const s = followSymlinks === false ? await lstat(path) : await stat(path);
        return { path, kind: kindOf(s), size: s.size, mtimeMs: s.mtimeMs, mode: s.mode, identity: `${s.dev}:${s.ino}` };
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
        throw error;
      }
    },
    "fs.readdir": async ({ path }) => {
      const entries = await readdir(path, { withFileTypes: true });
      const out: BoxFsDirEntry[] = [];
      for (const entry of entries) {
        const s = await lstat(`${path}/${entry.name}`).catch(() => null);
        out.push({ name: entry.name, kind: kindOf(entry), size: s?.size ?? 0, mtimeMs: s?.mtimeMs ?? 0 });
      }
      return out;
    },
    "fs.realpath": async ({ path }) => realpath(path),
    "fs.mkdir": async ({ path, recursive, mode }) => {
      await mkdir(path, { recursive: recursive ?? false, mode });
    },
    "fs.rename": async ({ from, to, noReplace }) => {
      if (!noReplace) return rename(from, to);
      await link(from, to);
      await rm(from);
    },
    "fs.rm": async ({ path, recursive = false, force = false }) => rm(path, { recursive, force }),
    "fs.chmod": async ({ path, mode }) => chmod(path, mode),
    "fs.symlink": async ({ target, path }) => symlink(target, path),
    "fs.watch": async ({ watchId, path, recursive }) => {
      if (!options.watch) return undefined;
      await stat(path);
      stopWatch(watchId);
      const watcher = fsWatch(path, { recursive }, (_event, name) => {
        const changed = name === null ? path : join(path, name.toString());
        events.emit("fs.change", { watchId, changes: [{ path: changed, type: "update" }] });
      });
      watcher.on("error", () => stopWatch(watchId));
      watchers.set(watchId, watcher);
      return undefined;
    },
    "fs.unwatch": async ({ watchId }) => {
      stopWatch(watchId);
      return undefined;
    },
    "sys.info": async () => sys,
    "sys.ports": async () => [],
    "sys.stats": async () => ({ cpuPercent: 0, memUsedBytes: 0, memTotalBytes: totalmem(), diskUsedBytes: 0, diskTotalBytes: 0, uptimeSeconds: 0 }),
    "proc.list": async () => [],
    "proc.signal": async () => undefined,
    "proc.release": async () => undefined,
    "forward.listen": async () => undefined,
    "forward.unlisten": async () => undefined,
    "agent.ensurePaths": async ({ paths }) => {
      for (const path of paths) await mkdir(path, { recursive: true });
    },
    "agent.update": async () => undefined,
    "agent.shutdown": async () => undefined,
    "ssh.keys": async () => {
      if (!options.capabilities?.includes("ssh-server")) throw Object.assign(new Error("UNKNOWN_METHOD ssh.keys"), { code: "UNKNOWN_METHOD" });
      return undefined;
    },
    // Sends nothing: the call is recorded in `calls`.
    "net.wake": async () => {
      if (!options.capabilities?.includes("wake-sender")) throw Object.assign(new Error("UNKNOWN_METHOD net.wake"), { code: "UNKNOWN_METHOD" });
      return undefined;
    }
  };

  const requireConnected = (): void => {
    if (!connected) throw Object.assign(new Error("Box is not connected"), { code: "BOX_NOT_CONNECTED" });
  };

  const connection: LocalBoxConnection = {
    boxId: options.boxId ?? "local-test-box",
    sys,
    paths: options.paths ?? { kind: "identity" },
    get connected() {
      return connected;
    },
    agentVersion: "test",
    capabilities: options.capabilities ?? [],
    sshHostKey: options.sshHostKey ?? null,
    get nics() {
      return nics;
    },
    calls,
    detachedProcs: (): BoxDetachedProcInfo[] => [],
    async request<K extends BoxMethodName<BoxHostToBoxMethods>>(
      method: K,
      params: BoxMethodParams<BoxHostToBoxMethods, K>,
      _options?: BoxRequestOptions
    ): Promise<BoxMethodResult<BoxHostToBoxMethods, K>> {
      requireConnected();
      calls.push({ method, params });
      const handler = handlers[method] as ((p: typeof params) => Promise<BoxMethodResult<BoxHostToBoxMethods, K>>) | undefined;
      if (!handler) throw new Error(`UNKNOWN_METHOD ${method}`);
      return handler(params);
    },
    async requestRaw(method: string, params: unknown): Promise<unknown> {
      requireConnected();
      calls.push({ method, params });
      throw new Error(`UNKNOWN_METHOD ${method}`);
    },
    exec(execOptions: BoxExecOptions): BoxProcess {
      requireConnected();
      return new LocalBoxProcess(execOptions);
    },
    attach(): BoxProcess {
      throw new Error("attach is not supported by the local box double");
    },
    async openTcp(port: number, host = "127.0.0.1"): Promise<Duplex> {
      requireConnected();
      return await new Promise((resolve, reject) => {
        const socket = createConnection({ port, host }, () => resolve(socket));
        socket.once("error", reject);
      });
    },
    async forwardToHost(boxPort: number, forwardOptions?: { hostPort?: number }): Promise<BoxHostForward> {
      const sockets = new Set<Socket>();
      const server = createServer((client) => {
        sockets.add(client);
        client.once("close", () => sockets.delete(client));
        const upstream = createConnection({ port: boxPort, host: "127.0.0.1" });
        client.pipe(upstream).pipe(client);
        upstream.on("error", () => client.destroy());
        client.on("error", () => upstream.destroy());
        client.once("close", () => upstream.destroy());
      });
      // A taken host port (EADDRINUSE) rejects, as the hub's forward does.
      await new Promise<void>((resolve, reject) => {
        const onError = (error: Error) => reject(error);
        server.once("error", onError);
        server.listen(forwardOptions?.hostPort ?? 0, "127.0.0.1", () => {
          server.off("error", onError);
          resolve();
        });
      });
      return {
        hostPort: (server.address() as AddressInfo).port,
        boxPort,
        // Open connections (a client's idle keep-alive ones too) go at once, as the hub's forward does it.
        close: () =>
          new Promise<void>((resolve) => {
            for (const socket of sockets) socket.destroy();
            server.close(() => resolve());
          })
      };
    },
    async openChannel(spec: BoxChannelSpec): Promise<Duplex> {
      requireConnected();
      const sshPort = spec.kind === "ssh" && options.capabilities?.includes("ssh-server") ? options.sshServerPort : undefined;
      if (spec.kind === "ssh" && sshPort === undefined) throw Object.assign(new Error("UNKNOWN_CHANNEL ssh"), { code: "UNKNOWN_CHANNEL" });
      if (spec.kind !== "tcp" && spec.kind !== "unix" && spec.kind !== "ssh") throw new Error(`openChannel(${spec.kind}) is not supported by the local box double`);
      const stream: Duplex = await new Promise((resolve, reject) => {
        const socket =
          spec.kind === "unix"
            ? createConnection(spec.path, () => resolve(socket))
            : spec.kind === "ssh"
              ? createConnection({ port: sshPort!, host: "127.0.0.1" }, () => resolve(socket))
              : createConnection({ port: spec.port, host: spec.host ?? "127.0.0.1" }, () => resolve(socket));
        socket.once("error", reject);
      });
      if (options.dropChannelsOnDisconnect) {
        channels.add(stream);
        stream.once("close", () => channels.delete(stream));
      }
      return stream;
    },
    async readFile(path: string, readOptions?: { offset?: number; length?: number }): Promise<Readable> {
      requireConnected();
      const start = readOptions?.offset ?? 0;
      const end = readOptions?.length !== undefined ? start + readOptions.length - 1 : undefined;
      return createReadStream(path, { start, end });
    },
    async writeFile(path: string, data: Readable | Uint8Array | string, writeOptions?: { mode?: number; mkdirs?: boolean }): Promise<void> {
      requireConnected();
      if (writeOptions?.mkdirs) await mkdir(dirname(path), { recursive: true });
      const tmp = `${path}.orq-tmp-${process.pid}-${Date.now()}`;
      const source = typeof data === "string" || data instanceof Uint8Array ? Readable.from([data]) : data;
      await pipeline(source, createWriteStream(tmp, { mode: writeOptions?.mode }));
      await rename(tmp, path);
    },
    async readTar(path: string): Promise<Readable> {
      requireConnected();
      const child = spawn("tar", ["-cf", "-", "-C", dirname(path), path.split("/").pop() ?? "."], { stdio: ["ignore", "pipe", "ignore"] });
      const out = new PassThrough();
      child.stdout.pipe(out);
      return out;
    },
    async writeTar(path: string, tar: Readable, tarOptions?: { compression?: "gzip" }): Promise<void> {
      requireConnected();
      await mkdir(path, { recursive: true });
      // As `orq-agent` does: `tar -xf -` as the box user (umask applies), the stream inflated first.
      const args = tarOptions?.compression === "gzip" ? ["-xzf", "-", "-C", path] : ["-xf", "-", "-C", path];
      const child = spawn("tar", args, { stdio: ["pipe", "ignore", "ignore"] });
      // Listened for before the pipeline: a tar that exits as soon as its input ends is not missed.
      const exited = new Promise<void>((resolve, reject) => {
        child.once("error", reject);
        child.once("exit", (code) => (code === 0 ? resolve() : reject(new Error(`tar exited ${code}`))));
      });
      // tar can finish at the archive's EOF blocks before the producer ends its
      // stream. As orq-agent does, trust its exit status for a closed stdin,
      // while still consuming the source and propagating producer failures.
      const input = new PassThrough();
      child.stdin.on("error", () => undefined);
      child.stdin.once("close", () => input.resume());
      input.pipe(child.stdin);
      try {
        await Promise.all([pipeline(tar, input), exited]);
      } catch (error) {
        input.destroy();
        tar.destroy();
        child.kill("SIGTERM");
        await exited.catch(() => undefined);
        throw error;
      }
    },
    onEvent(name: string, listener: (data: unknown) => void): () => void {
      events.on(name, listener);
      return () => events.off(name, listener);
    },
    onStatus(listener: (isConnected: boolean) => void): () => void {
      status.on("status", listener);
      return () => status.off("status", listener);
    },
    setConnected(next: boolean): void {
      if (next === connected) return;
      connected = next;
      if (!next) {
        for (const watchId of [...watchers.keys()]) stopWatch(watchId);
        for (const stream of [...channels]) stream.destroy();
      }
      status.emit("status", next);
    },
    emitEvent(name: string, data: unknown): void {
      if (name === BOX_NICS_EVENT) nics = parseBoxNics((data as { nics?: unknown } | null)?.nics) ?? nics;
      events.emit(name, data);
    }
  };
  return connection;
}
