/**
 * A scripted Mac box for box-host tests: a `BoxConnection` whose exec, files, detached processes
 * and forwards act like a Blacksmith Mac running `xcrun simctl`, expo-device-hub and agent-device,
 * and a `fetch` that answers for the forwarded hub and agent-device ports. Every command and hub
 * call is logged in order. For tests only.
 */

import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { PassThrough, Readable, Writable } from "node:stream";

import type { BoxDetachedProcInfo, BoxSysInfo } from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import type { BoxConnection, BoxExecOptions, BoxHostForward, BoxProcess } from "../../../boxes/contracts.ts";
import { localSysInfo } from "../../../boxes/testing.ts";
import { DEVICE_TOOL_VERSIONS, SIMSLIM_INSTALL_SCRIPT, SIMSLIM_RELEASE } from "../../../boxes/github/device-cache.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { BoxDeviceHost, type BoxDeviceHostDeps } from "./host.ts";
import { AGENT_DEVICE_START_SCRIPT, HUB_PROC_ID, INSTALL_TOOLS_SCRIPT, PROBE_SCRIPT } from "./remote.ts";
import { FRAME_SIZE_SCRIPT } from "./simctl.ts";

/** What `simctl list -j devicetypes runtimes` answers on the fake Mac (Xcode 26.6 on Blacksmith). */
export const FAKE_SIM_CATALOG = {
  devicetypes: [
    { name: "iPhone 17 Pro", identifier: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro", productFamily: "iPhone" },
    { name: "iPhone 17 Pro Max", identifier: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max", productFamily: "iPhone" },
    { name: "iPad Pro 13-inch (M4)", identifier: "com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M4-8GB", productFamily: "iPad" }
  ],
  runtimes: [
    {
      identifier: "com.apple.CoreSimulator.SimRuntime.iOS-26-2",
      name: "iOS 26.2",
      version: "26.2",
      platform: "iOS",
      isAvailable: true,
      supportedDeviceTypes: [
        { name: "iPhone 17 Pro", identifier: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro", productFamily: "iPhone" },
        { name: "iPad Pro 13-inch (M4)", identifier: "com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M4-8GB", productFamily: "iPad" }
      ]
    },
    {
      identifier: "com.apple.CoreSimulator.SimRuntime.iOS-27-0",
      name: "iOS 27.0",
      version: "27.0",
      platform: "iOS",
      isAvailable: true,
      supportedDeviceTypes: [
        { name: "iPhone 17 Pro", identifier: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro", productFamily: "iPhone" },
        { name: "iPhone 17 Pro Max", identifier: "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max", productFamily: "iPhone" },
        { name: "iPad Pro 13-inch (M4)", identifier: "com.apple.CoreSimulator.SimDeviceType.iPad-Pro-13-inch-M4-8GB", productFamily: "iPad" }
      ]
    }
  ]
};

interface FakeSim {
  udid: string;
  name: string;
  state: "Shutdown" | "Booted";
  runtimeId: string;
  /** simslim's overrides applied. */
  slim?: boolean;
}

/** The fake Mac's RAM (a Blacksmith 6 vCPU M4: 24 GB). */
export const FAKE_MAC_MEM_BYTES = 24 * 1024 ** 3;
/** What `simslim top` measures for a booted simulator. */
export const FAKE_SLIM_SIM_BYTES = 0.9 * 1024 ** 3;
export const FAKE_STOCK_SIM_BYTES = 3.8 * 1024 ** 3;

/** A box process of a fake box: it ends when told to ({@link FakeProcess.finish}) or when it is killed. */
export class FakeProcess extends EventEmitter implements BoxProcess {
  readonly stdin = new Writable({ write: (_chunk, _encoding, done) => done() });
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;
  killed = false;

  constructor(
    readonly pid: number,
    readonly procId: string | null,
    private readonly onKill?: () => void
  ) {
    super();
  }

  finish(code: number, stdout = "", stderr = ""): void {
    setImmediate(() => {
      this.stdout.end(stdout);
      this.stderr.end(stderr);
      this.exitCode = code;
      this.emit("exit", code, null);
    });
  }

  kill(signal: NodeJS.Signals = "SIGTERM"): boolean {
    if (this.exitCode !== null || this.signalCode !== null) return false;
    this.killed = true;
    this.onKill?.();
    this.signalCode = signal;
    this.stdout.end();
    this.stderr.end();
    this.emit("exit", null, signal);
    return true;
  }

  resize(): void {}
}

export interface FakeMacBoxOptions {
  /** Tools already restored from the cache. */
  toolsInstalled?: boolean;
  vm?: boolean;
  nodeVersion?: string | null;
  /** simslim installs and runs (default: the Mac is "unsupported", simulators boot stock). */
  simslim?: boolean;
}

export class FakeMacBox {
  private readonly pendingCommands = new Set<Promise<void>>();

  /** Finite command exit receipts, including commands their continuations start. */
  async drain(): Promise<void> {
    for (;;) {
      await new Promise((resolve) => setImmediate(resolve));
      if (this.pendingCommands.size === 0) return;
      await Promise.all([...this.pendingCommands]);
    }
  }

  readonly log: string[] = [];
  readonly files = new Map<string, string>();
  readonly sims = new Map<string, FakeSim>();
  /** Directories that exist (`fs.stat`), e.g. a restored runner cache. */
  readonly dirs = new Set<string>();
  readonly hubToken = "hub-session-token-SECRET";
  readonly agentToken = "agent-device-token-SECRET";
  readonly hubPort = 41_234;
  readonly agentPort = 42_345;
  readonly sys: BoxSysInfo;
  /** Every exec's options, for checks that no secret reaches argv or env. */
  readonly execs: BoxExecOptions[] = [];
  hub: { proc: FakeProcess; pid: number; running: boolean } | null = null;
  agentRunning = false;
  /** Hold publication of the external hub state file for startup-wait scenarios. */
  hubStateReady: Promise<void> | null = null;
  connected = true;
  /** Successive screenshot sizes (bytes) `simctl io screenshot` answers; the last repeats. */
  frames = [2_400_000];
  vm: boolean;
  nodeVersion: string | null;
  /** Make the next `simctl <verb>` (or `simslim <verb>`) fail. */
  failNext: string | null = null;
  /** What `bsdtar -tf` / `-tvf` list for an uploaded archive. */
  archiveListing = {
    names: "Payload/\nPayload/Demo.app/\nPayload/Demo.app/Info.plist\n",
    verbose:
      "drwxr-xr-x  0 runner staff       0 Oct 27 07:32 Payload/\n" +
      "drwxr-xr-x  0 runner staff       0 Oct 27 07:32 Payload/Demo.app/\n" +
      "-rw-r--r--  0 runner staff       3 Oct 27 07:32 Payload/Demo.app/Info.plist\n"
  };
  /** Hold every `simslim on` until released (tests of preemption); null: answer at once. */
  holdSlim: Promise<void> | null = null;
  /** Hold every `simctl bootstatus` until released; null: answer at once. */
  holdBootStatus: Promise<void> | null = null;
  /** Hold every signal to the hub process until released; null: it goes at once. */
  holdHubSignal: Promise<void> | null = null;
  private readonly status = new EventEmitter();
  private nextPid = 5000;
  private nextUdid = 1;
  private readonly openForwards = new Set<number>();

  constructor(private readonly options: FakeMacBoxOptions = {}) {
    this.sys = localSysInfo({ os: "darwin", arch: "arm64", home: "/Users/runner", user: "runner" });
    this.vm = options.vm ?? true;
    this.nodeVersion = options.nodeVersion === undefined ? "v22.11.0" : options.nodeVersion;
    if (options.toolsInstalled) this.installTools("/var/lib/orquester/devices/tools");
  }

  get forwards(): number[] {
    return [...this.openForwards];
  }

  setConnected(connected: boolean): void {
    this.connected = connected;
    this.status.emit("status", connected);
  }

  private installTools(tools: string): void {
    for (const [name, version] of Object.entries(DEVICE_TOOL_VERSIONS)) {
      this.files.set(`${tools}/node_modules/${name}/package.json`, JSON.stringify({ name, version }));
    }
  }

  private simctl(args: string[]): { code: number; stdout?: string; stderr?: string } {
    const [verb, ...rest] = args;
    if (this.failNext === verb) {
      this.failNext = null;
      return { code: 1, stderr: `An error was encountered processing the command (${verb}).` };
    }
    switch (verb) {
      case "list":
        if (rest.includes("devices")) {
          const devices: Record<string, unknown[]> = {};
          for (const sim of this.sims.values()) {
            (devices[sim.runtimeId] ??= []).push({ udid: sim.udid, name: sim.name, state: sim.state, isAvailable: true });
          }
          return { code: 0, stdout: JSON.stringify({ devices }) };
        }
        return { code: 0, stdout: JSON.stringify(FAKE_SIM_CATALOG) };
      case "create": {
        const udid = `0000000${this.nextUdid++}-AAAA-BBBB-CCCC-DDDDDDDDDDDD`.slice(-36);
        this.sims.set(udid, { udid, name: rest[0]!, state: "Shutdown", runtimeId: rest[2]! });
        return { code: 0, stdout: `${udid}\n` };
      }
      case "boot": {
        const sim = this.sims.get(rest[0]!);
        if (!sim) return { code: 1, stderr: "Invalid device" };
        sim.state = "Booted";
        return { code: 0 };
      }
      case "bootstatus":
        return this.sims.get(rest[0]!)?.state === "Booted" ? { code: 0 } : { code: 1, stderr: "not booted" };
      case "shutdown": {
        const sim = this.sims.get(rest[0]!);
        if (!sim) return { code: 1, stderr: "Invalid device" };
        if (sim.state === "Shutdown") return { code: 149, stderr: "Unable to shutdown device in current state: Shutdown" };
        sim.state = "Shutdown";
        return { code: 0 };
      }
      case "delete":
        return this.sims.delete(rest[0]!) ? { code: 0 } : { code: 1, stderr: "Invalid device" };
      case "rename": {
        const sim = this.sims.get(rest[0]!);
        if (!sim) return { code: 1, stderr: "Invalid device" };
        sim.name = rest[1]!;
        return { code: 0 };
      }
      default:
        return { code: 0 };
    }
  }

  private simslim(args: string[]): { code: number; stdout?: string; stderr?: string } {
    const [verb, udid, ...rest] = args;
    if (this.failNext === `simslim ${verb}`) {
      this.failNext = null;
      return { code: 1, stderr: `simslim ${verb} failed` };
    }
    const sim = udid ? this.sims.get(udid) : undefined;
    switch (verb) {
      case "on":
        if (!sim) return { code: 1, stderr: `no simulator with udid ${udid}` };
        sim.slim = true;
        if (!rest.includes("--no-reboot")) sim.state = rest.includes("--preserve-boot-state") && sim.state === "Shutdown" ? "Shutdown" : "Booted";
        return { code: 0, stdout: "Done.\n" };
      case "verify":
        if (!sim || sim.state !== "Booted") return { code: 1, stderr: "simulator must be booted" };
        return { code: sim.slim ? 0 : 1, stdout: JSON.stringify({ udid, ok: sim.slim === true, ...(sim.slim ? {} : { missing: ["com.apple.Spotlight"] }) }) };
      case "top": {
        const sims = [...this.sims.values()]
          .filter((entry) => entry.state === "Booted")
          .map((entry) => ({
            udid: entry.udid,
            name: entry.name,
            state: "Booted",
            platform: "iOS",
            osVersion: "27.0",
            set: "default",
            managedDisabled: entry.slim ? 170 : 0,
            managedTotal: 176,
            memory: { processes: entry.slim ? 70 : 258, bytes: entry.slim ? FAKE_SLIM_SIM_BYTES : FAKE_STOCK_SIM_BYTES, cpu: 1.5 }
          }));
        return { code: 0, stdout: JSON.stringify({ sims: sims.length ? sims : null, totalBytes: sims.reduce((total, entry) => total + entry.memory.bytes, 0) }) };
      }
      default:
        return { code: 2, stderr: `unknown command ${verb}` };
    }
  }

  connection(): BoxConnection {
    const box = this;
    const exec = (options: BoxExecOptions): BoxProcess => {
      if (!box.connected) throw Object.assign(new Error("Box is not connected"), { code: "BOX_NOT_CONNECTED" });
      box.execs.push(options);
      const args = options.args ?? [];
      const proc = new FakeProcess(box.nextPid++, options.detach?.procId ?? null);
      if (!options.detach) {
        const done = new Promise<void>((resolve) => proc.once("exit", () => resolve()));
        box.pendingCommands.add(done);
        void done.then(() => box.pendingCommands.delete(done));
      }
      if (options.command === "/bin/sh" && args[0] === "-c") {
        const script = args[1];
        if (script === PROBE_SCRIPT) {
          box.log.push("probe");
          const node = box.nodeVersion ? "/Users/runner/hostedtoolcache/node/22.11.0/arm64/bin/node" : "";
          proc.finish(
            0,
            [
              "path=/opt/homebrew/bin:/usr/bin:/bin",
              "os=Darwin",
              `node=${node}`,
              ...(box.nodeVersion ? [`node_version=${box.nodeVersion}`] : []),
              "npm=/usr/local/bin/npm",
              `vm=${box.vm ? 1 : 0}`,
              "xcode=Xcode 26.6 Build version 17E202 ",
              "simctl=1"
            ].join("\n") + "\n"
          );
        } else if (script === INSTALL_TOOLS_SCRIPT) {
          box.log.push("install-tools");
          box.installTools(options.env?.TOOLS ?? "");
          proc.finish(0, "added 120 packages\n");
        } else if (script === 'exec "$@" > /dev/null') {
          box.log.push(`hub-start ${args.slice(5).join(" ")}`);
          const stateDir = options.env?.EXPO_DEVICE_HUB_STATE_DIR ?? "";
          const hubProc = new FakeProcess(box.nextPid++, HUB_PROC_ID, () => {
            if (box.hub) box.hub.running = false;
            box.files.delete(`${stateDir}/server-${box.hubPort}.json`);
          });
          box.hub = { proc: hubProc, pid: hubProc.pid, running: true };
          const publishState = () => box.files.set(`${stateDir}/server-${box.hubPort}.json`, JSON.stringify({ pid: hubProc.pid, port: box.hubPort, url: "x", token: box.hubToken }));
          if (box.hubStateReady) void box.hubStateReady.then(publishState);
          else publishState();
          return hubProc;
        } else if (script === SIMSLIM_INSTALL_SCRIPT) {
          box.log.push("simslim-install");
          proc.finish(0, box.options.simslim ? `simslim ${SIMSLIM_RELEASE.version}\n` : "simslim-unsupported test Mac\n");
        } else if (script === FRAME_SIZE_SCRIPT) {
          box.log.push(`frame ${args[3]}`);
          const size = box.frames.length > 1 ? box.frames.shift()! : (box.frames[0] ?? 0);
          proc.finish(0, `${size}\n`);
        } else {
          box.log.push(`sh ${args[2] ?? ""}`);
          proc.finish(0);
        }
        return proc;
      }
      if (options.command === "xcrun" && args[0] === "simctl") {
        box.log.push(`simctl ${args.slice(1).join(" ")}`);
        const answer = () => {
          const result = box.simctl(args.slice(1));
          proc.finish(result.code, result.stdout ?? "", result.stderr ?? "");
        };
        if (args[1] === "bootstatus" && box.holdBootStatus) void box.holdBootStatus.then(() => (proc.killed ? undefined : answer()));
        else answer();
        return proc;
      }
      if (args[0] === "-e" && args[1] === AGENT_DEVICE_START_SCRIPT) {
        box.log.push("agent-device-start");
        box.agentRunning = true;
        proc.finish(0, `${JSON.stringify({ httpPort: box.agentPort, token: box.agentToken })}\n`);
        return proc;
      }
      if (options.command.endsWith("/simslim")) {
        const at = args.findIndex((arg) => !arg.startsWith("-"));
        const shown: string[] = [];
        for (let i = at; i < args.length; i += 1) {
          if (args[i] === "--profile") i += 1;
          else shown.push(args[i]!);
        }
        box.log.push(`simslim ${shown.join(" ")}`);
        const answer = () => {
          const result = box.simslim(args.slice(at));
          proc.finish(result.code, result.stdout ?? "", result.stderr ?? "");
        };
        if (args[at] === "on" && box.holdSlim) void box.holdSlim.then(() => (proc.killed ? undefined : answer()));
        else answer();
        return proc;
      }
      if (options.command === "/usr/sbin/sysctl") {
        box.log.push("sysctl hw.memsize");
        proc.finish(0, `${FAKE_MAC_MEM_BYTES}\n`);
        return proc;
      }
      if (args[0]?.endsWith("agent-device.mjs")) {
        box.log.push(`agent-device ${args.slice(1).join(" ")}`);
        if (args[1] === "daemon" && args[2] === "stop") box.agentRunning = false;
        proc.finish(0, "{}\n");
        return proc;
      }
      box.log.push(`${options.command} ${args.join(" ")}`);
      if (options.command === "find") proc.finish(0, `${args[0]}/Payload/Demo.app\n`);
      else if (options.command === "bsdtar") proc.finish(0, args[0] === "-tvf" ? box.archiveListing.verbose : box.archiveListing.names);
      else proc.finish(0);
      return proc;
    };

    const procs = (): BoxDetachedProcInfo[] =>
      box.hub
        ? [{ procId: HUB_PROC_ID, pid: box.hub.running ? box.hub.pid : null, running: box.hub.running, exitCode: null, signal: null, outputBytes: 0, bufferStart: 0 }]
        : [];

    const connection = {
      boxId: "mac1",
      sys: box.sys,
      paths: { kind: "identity" as const },
      get connected() {
        return box.connected;
      },
      agentVersion: "test",
      detachedProcs: procs,
      async request(method: string, params: Record<string, unknown>) {
        if (!box.connected) throw Object.assign(new Error("Box is not connected"), { code: "BOX_NOT_CONNECTED" });
        switch (method) {
          case "proc.list":
            return procs();
          case "proc.signal":
            await box.holdHubSignal;
            box.log.push(`proc.signal ${String(params.signal)}`);
            if (box.hub?.running) box.hub.proc.kill(params.signal as NodeJS.Signals);
            return undefined;
          case "proc.release":
            if (box.hub && !box.hub.running) box.hub = null;
            return undefined;
          case "fs.mkdir":
            return undefined;
          case "fs.stat":
            return box.dirs.has(String(params.path)) ? { path: params.path, kind: "dir", size: 0, mtimeMs: 0, mode: 0o755, identity: "1:1" } : null;
          case "fs.readdir": {
            const prefix = `${String(params.path)}/`;
            return [...box.files.keys()].filter((path) => path.startsWith(prefix) && !path.slice(prefix.length).includes("/")).map((path) => ({ name: path.slice(prefix.length), kind: "file", size: 1, mtimeMs: 0 }));
          }
          case "fs.rm":
            for (const path of [...box.files.keys()]) if (path === params.path || path.startsWith(`${String(params.path)}/`)) box.files.delete(path);
            return undefined;
          default:
            throw new Error(`UNKNOWN_METHOD ${method}`);
        }
      },
      async requestRaw() {
        throw new Error("UNKNOWN_METHOD");
      },
      exec,
      attach() {
        throw new Error("attach is not supported");
      },
      async openTcp() {
        throw new Error("openTcp is not supported");
      },
      async forwardToHost(boxPort: number): Promise<BoxHostForward> {
        const hostPort = boxPort + 1000;
        box.openForwards.add(hostPort);
        return {
          hostPort,
          boxPort,
          close: async () => void box.openForwards.delete(hostPort)
        };
      },
      async openChannel() {
        throw new Error("openChannel is not supported");
      },
      async readFile(path: string) {
        if (!box.connected) throw new Error("Box is not connected");
        const text = box.files.get(path);
        if (text === undefined) throw Object.assign(new Error(`ENOENT: ${path}`), { code: "ENOENT" });
        return Readable.from([Buffer.from(text)]);
      },
      async writeFile(path: string, data: Readable | Uint8Array | string) {
        const chunks: Buffer[] = [];
        if (typeof data === "string" || data instanceof Uint8Array) chunks.push(Buffer.from(data));
        else for await (const chunk of data) chunks.push(Buffer.from(chunk as Buffer));
        box.files.set(path, Buffer.concat(chunks).toString("utf8"));
        box.log.push(`write ${path}`);
      },
      async readTar() {
        throw new Error("readTar is not supported");
      },
      async writeTar() {
        throw new Error("writeTar is not supported");
      },
      onEvent() {
        return () => undefined;
      },
      onStatus(listener: (connected: boolean) => void) {
        box.status.on("status", listener);
        return () => void box.status.off("status", listener);
      }
    };
    return connection as unknown as BoxConnection;
  }

  /** `fetch` for the forwarded ports (host port = box port + 1000). */
  readonly fetch: typeof fetch = async (input, init) => {
    const url = new URL(typeof input === "string" ? input : input instanceof URL ? input.href : input.url);
    const port = Number(url.port) - 1000;
    const auth = new Headers(init?.headers).get("authorization");
    const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (!this.connected || !this.openForwards.has(Number(url.port))) throw new TypeError("fetch failed: ECONNREFUSED");
    if (port === this.hubPort) {
      if (!this.hub?.running) throw new TypeError("fetch failed: ECONNREFUSED");
      if (url.pathname === "/readyz") return new Response("ok");
      if (auth !== `Bearer ${this.hubToken}`) return json(401, { error: "unauthorized" });
      const body = init?.body ? (JSON.parse(String(init.body)) as { udid?: string }) : {};
      this.log.push(`hub ${url.pathname} ${body.udid ?? ""}`.trim());
      if (url.pathname.endsWith("/grid/api/shutdown")) {
        const sim = body.udid ? this.sims.get(body.udid) : undefined;
        if (sim) sim.state = "Shutdown";
      }
      return json(200, { ok: true });
    }
    if (port === this.agentPort) {
      if (!this.agentRunning) throw new TypeError("fetch failed: ECONNREFUSED");
      return url.pathname === "/health" ? new Response("ok") : json(404, {});
    }
    throw new TypeError("fetch failed: ECONNREFUSED");
  };
}

export function boxRecord(overrides: Partial<StoredBox> = {}): StoredBox {
  return {
    id: "mac1",
    purpose: "device-host",
    kind: "macos",
    provider: "blacksmith",
    region: "blacksmith",
    size: "6vcpu",
    sizeLabel: "6 vCPU M4 · 24 GB",
    name: "orq-mac1",
    hourlyUsd: 4.8,
    createdAt: "2026-10-27T10:00:00.000Z",
    readyAt: "2026-10-27T10:02:00.000Z",
    deadlineAt: "2026-10-27T14:00:00.000Z",
    state: "ready",
    ...overrides
  } as StoredBox;
}

/** A ready iPhone 17 Pro lease on the Mac `boxRecord` describes. */
export function lease(id: string, deviceId: string | null): StoredDeviceLease {
  return {
    id,
    threadId: "t1",
    hostId: "box:mac1",
    deviceId,
    platform: "ios",
    profile: "iphone-17-pro",
    name: "iPhone 17 Pro",
    osVersion: "iOS 27.0",
    state: "ready",
    controller: "agent",
    openedBy: "agent",
    createdAt: "2026-10-27T10:05:00.000Z",
    lastUsedAt: "2026-10-27T10:05:00.000Z"
  };
}

export async function until(check: () => boolean, what: string): Promise<void> {
  for (let tries = 0; tries < 500; tries += 1) {
    if (check()) return;
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.fail(`timed out waiting for ${what}`);
}

/** A `BoxDeviceHost` of `box`; the agent-device CLI "installed" on this machine is `localCli`. */
export function boxDeviceHost(
  setup: { box: FakeMacBox; appDir: string; localCli: string } & Pick<BoxDeviceHostDeps, "settings" | "activeLeases">,
  overrides: Partial<BoxDeviceHostDeps> = {}
): BoxDeviceHost {
  const { box, localCli, ...deps } = setup;
  const connection = box.connection();
  return new BoxDeviceHost({
    boxId: "mac1",
    kind: "box",
    label: "Mac host (Blacksmith, 6 vCPU M4)",
    toolchain: { toolBin: () => localCli } as unknown as DeviceToolchain,
    record: () => boxRecord(),
    connection: () => connection,
    logger: { info: () => undefined, warn: () => undefined, error: () => undefined },
    fetch: box.fetch,
    ...deps,
    ...overrides
  });
}
