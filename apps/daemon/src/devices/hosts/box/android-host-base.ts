/**
 * What the Android device hosts on another machine share (`android-host.ts` for Linux and an Apple
 * Silicon Mac, `win32-android-host.ts` for Windows): reattaching to what runs there, the hub and the
 * agent-device daemon with their forwards, emulator launches and stops, the capacity gate, the
 * machine's state file, and phase, progress and timers. A host adds its probe, its installs, its
 * golden snapshots and what a lease boots ({@link BoxAndroidHostBase.runPrepare}, `bootNow`).
 */

import { randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import { readFileSync } from "node:fs";
import { posix } from "node:path";
import type { Readable } from "node:stream";

import {
  DEVICE_ERROR_CODES,
  deviceKey,
  deviceProfile,
  type DeviceCapacity,
  type DeviceHostBoxInfo,
  type DeviceHostPoolInfo,
  type DeviceHostReadiness,
  type DeviceProfile,
  type DeviceReadinessCheck,
  type DevicesSettings,
  type DeviceSummary,
  type MachineProblem
} from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import type { BoxConnection, BoxHostForward } from "../../../boxes/contracts.ts";
import { DEVICE_TOOL_VERSIONS } from "../../../boxes/github/device-cache.ts";
import { AgentDeviceDaemon } from "../../android/agent-device-daemon.ts";
import { avdName } from "../../android/avd-config.ts";
import { allocateEmulatorPorts, emulatorLogFailure, findQemuPid, type KvmMode, serialOf, signalLauncher, spawnEmulator, stopEmulator, verifyEmulator, waitForBootCompleted, type EmulatorLaunch } from "../../android/emulator.ts";
import { appdirMarker, type AndroidLayout } from "../../android/env.ts";
import { lastLine } from "../../android/exec.ts";
import type { DeviceExecutor } from "../../android/executor.ts";
import { LEASE_BOOT_SCRIPT } from "../../android/golden.ts";
import { HUB_LAUNCHER, HubSupervisor } from "../../android/hub.ts";
import { delay, processMatches } from "../../android/procs.ts";
import { FIX_ACTIONS } from "../../android/readiness.ts";
import { emptyHostState, type EmulatorRecord, type HostStateFile, type HubRecord, parseHostState, planReattach, serializeHostState } from "../../android/state.ts";
import type { DirectStreamGate } from "../../direct/machine-gate.ts";
import { DeviceError } from "../../errors.ts";
import type { AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostProgress, DeviceHostState } from "../../host.ts";
import { adbPath, packageRevision } from "../../toolchain/android-sdk.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { boxAgentDeviceConfigPath, removeAgentDeviceConfig } from "./agent-device-config.ts";
import { listening } from "./android-executor.ts";
import { boxAvdState } from "./android-remote.ts";
import { localAgentDeviceEntry } from "./local-agent-device.ts";
import { installedToolVersion } from "./remote.ts";

const COMMAND_MS = 2 * 60_000;
const AGENT_CHECK_MS = 30_000;
/** A teardown's wait for boots in flight. */
const TEARDOWN_WAIT_MS = 2 * 60_000;

/** The deadlines and intervals that differ per host. */
interface BoxAndroidHostTiming {
  /** A lease's boot to `sys.boot_completed`. */
  bootMs: number;
  sampleMs: number;
  /** Between looks for the emulator process its launcher starts. */
  pidPollMs: number;
  killServerMs: number;
}

export interface BoxAndroidHostBaseDeps {
  boxId: string;
  label: string;
  appDir: string;
  /** This machine's pinned tools (the agent-device CLI the actions layer runs here). */
  toolchain?: DeviceToolchain;
  record(): StoredBox | undefined;
  connection(): BoxConnection | undefined;
  settings(): DevicesSettings;
  activeLeases(): readonly StoredDeviceLease[];
  logger: Pick<Console, "info" | "warn" | "error">;
  /** An own machine: the stream gate for the viewer's direct routes. */
  directGate?: DirectStreamGate;
}

export type Phase = "pending" | "preparing" | "ready" | "needs-setup" | "failed" | "stopped";

/** One at a time per key. */
class KeyedQueue {
  private readonly tails = new Map<string, Promise<unknown>>();

  run<T>(key: string, fn: () => Promise<T>): Promise<T> {
    const next = (this.tails.get(key) ?? Promise.resolve()).catch(() => undefined).then(fn);
    const tail = next.catch(() => undefined);
    this.tails.set(key, tail);
    void tail.then(() => {
      if (this.tails.get(key) === tail) this.tails.delete(key);
    });
    return next;
  }
}

export abstract class BoxAndroidHostBase<Deps extends BoxAndroidHostBaseDeps> implements DeviceHost {
  abstract readonly kind: "box" | "byo";
  readonly label: string;
  readonly platforms = ["android"] as const;

  /** Where the Android tooling runs: the machine. */
  protected abstract readonly x: DeviceExecutor;
  protected abstract readonly timing: BoxAndroidHostTiming;

  private readonly events = new EventEmitter();
  protected phase: Phase = "pending";
  protected detail: string | null = null;
  protected working: string | null = null;
  protected checkedAt: string | null = null;
  private preparing: Promise<void> | null = null;
  /** Aborts the prepare in progress ({@link stopPreparing}). */
  private prepareAbort = new AbortController();
  private readonly progressListeners = new Set<(progress: DeviceHostProgress) => void>();
  protected layoutValue: AndroidLayout | null = null;
  protected env: NodeJS.ProcessEnv | null = null;
  protected hub: HubSupervisor | null = null;
  private hubRecord: HubRecord | null = null;
  protected agent: AgentDeviceDaemon | null = null;
  private agentForward: BoxHostForward | null = null;
  protected localCli: string | null = null;
  protected toolVersions: { hub: string | null; agent: string | null } | null = null;
  protected readonly emulators = new Map<string, EmulatorRecord>();
  /** Open proxied streams per device. */
  private readonly viewers = new Map<string, number>();
  private readonly reserved = new Set<number>();
  protected readonly queue = new KeyedQueue();
  private readonly inFlight = new Set<Promise<unknown>>();
  protected stateExtra: HostStateFile["extra"] = {};
  private stateWrites: Promise<void> = Promise.resolve();
  protected memAvailable: number | null = null;
  /** When the probe or the memory sample last ran (the capacity basis's `probedAt`). */
  protected sampledAt: string | null = null;
  private timers: ReturnType<typeof setInterval>[] = [];
  private tearingDown = false;
  private disposed = false;

  constructor(
    protected readonly deps: Deps,
    readonly id: string
  ) {
    this.label = deps.label;
  }

  // -------------------------------------------------------------------------
  // What each host answers for itself
  // -------------------------------------------------------------------------

  abstract state(): DeviceHostState;
  abstract refreshReadiness(signal?: AbortSignal): Promise<DeviceHostReadiness>;
  abstract capacity(): DeviceCapacity;
  abstract problems(): MachineProblem[];
  abstract box(): DeviceHostBoxInfo | null;
  abstract pool(): DeviceHostPoolInfo | null;
  abstract destroy(): Promise<void>;

  protected abstract runPrepare(signal: AbortSignal): Promise<void>;
  protected abstract bootNow(request: DeviceBootRequest, signal: AbortSignal, onProgress?: (progress: DeviceHostProgress) => void): Promise<DeviceBootResult>;
  protected abstract checks(): DeviceReadinessCheck[];
  protected abstract capacityTotal(): number;
  /** The Node the hub and the agent-device daemon run with there. */
  protected abstract nodePath(): string;
  protected abstract kvmMode(): KvmMode;
  /** The environment an emulator with this GPU mode starts in. */
  protected abstract launchEnv(gpu: string | undefined): NodeJS.ProcessEnv;
  /** The files an emulator logs to. */
  protected abstract logFiles(logPath: string): string[];
  protected abstract emulatorLog(logPath: string): Promise<string>;

  /** A profile as this host runs it. */
  protected hostProfile(profile: DeviceProfile): DeviceProfile {
    return profile;
  }

  /** The capacity, in the message that refuses a device beyond it. */
  protected capacityLimit(total: number): string {
    return `${total} emulators now`;
  }

  // -------------------------------------------------------------------------
  // Status
  // -------------------------------------------------------------------------

  /** The machine's other device host changed what it holds: capacity may have changed. */
  siblingChanged(): void {
    this.emitChange();
  }

  get boxId(): string {
    return this.deps.boxId;
  }

  readiness(): DeviceHostReadiness {
    const checks = this.checks();
    return { ready: checks.every((check) => check.state === "ok"), checks, checkedAt: this.checkedAt };
  }

  hubOrigin(): string | null {
    return this.hub?.origin() ?? null;
  }

  hubToken(): string | null {
    return this.hub?.token() ?? null;
  }

  /** Android streams by serial (serve-emu); there is no iOS here. */
  streamCapabilities(): { iosH264: boolean } {
    return { iosH264: false };
  }

  viewerActive(): void {
    this.hub?.noteViewer();
  }

  viewersChanged(deviceId: string, count: number): void {
    if (count > 0) this.viewers.set(deviceId, count);
    else this.viewers.delete(deviceId);
    this.hub?.setViewers([...this.viewers.values()].reduce((sum, n) => sum + n, 0));
  }

  agentDeviceConfigPath(): string | null {
    return this.agent?.configPath() ?? null;
  }

  /** agent-device runs on this machine and reaches the box's daemon through the `--config` file's forwarded URL. */
  agentDeviceCommand(): AgentDeviceCommand {
    const entry = this.localCli ?? localAgentDeviceEntry(this.deps.appDir, this.deps.toolchain);
    if (!entry) throw new DeviceError("UNAVAILABLE", `agent-device is not installed on this machine yet; it installs when ${this.label} is prepared. Try again shortly.`);
    this.localCli = entry;
    return { command: process.execPath, args: [entry], env: {} };
  }

  isReady(): boolean {
    return this.phase === "ready" && this.deps.connection()?.connected === true;
  }

  // -------------------------------------------------------------------------
  // Preparing
  // -------------------------------------------------------------------------

  async ensureReady(signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<void> {
    const link = this.deps.connection();
    if (!link?.connected) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} is not connected${this.kind === "byo" ? ": start orq-agent on it" : ""}.`);
    await this.prepare(link, signal, onProgress);
  }

  /** Install and start what is missing (joins a run in progress). */
  prepare(_link: BoxConnection, signal: AbortSignal, onProgress?: (progress: DeviceHostProgress) => void): Promise<void> {
    if (this.disposed || this.tearingDown) return Promise.reject(new DeviceError("UNAVAILABLE", `${this.label} is no longer a device host.`));
    if (onProgress) this.progressListeners.add(onProgress);
    const run =
      this.preparing ??
      (this.preparing = this.runPrepare(AbortSignal.any([signal, this.prepareAbort.signal])).finally(() => {
        this.preparing = null;
        this.progressListeners.clear();
      }));
    return onProgress ? run.finally(() => this.progressListeners.delete(onProgress)) : run;
  }

  /** End the prepare in progress (it rejects with `CANCELLED`) and wait for it: what it started is then known, and can be stopped. */
  private async stopPreparing(): Promise<void> {
    this.prepareAbort.abort(new DeviceError("CANCELLED", `${this.label} was stopped while it was being prepared.`));
    this.prepareAbort = new AbortController();
    await this.preparing?.catch(() => undefined);
  }

  protected async readToolVersions(): Promise<void> {
    const tools = this.layout().tools;
    const read = async (name: string) => installedToolVersion(await this.x.readText(posix.join(tools, "node_modules", name, "package.json")));
    const [hub, agent] = await Promise.all([read("expo-device-hub"), read("agent-device")]);
    this.toolVersions = { hub, agent };
  }

  protected toolsCurrent(): boolean {
    return this.toolVersions?.hub === DEVICE_TOOL_VERSIONS["expo-device-hub"] && this.toolVersions?.agent === DEVICE_TOOL_VERSIONS["agent-device"];
  }

  protected async emulatorRevision(): Promise<string | null> {
    return packageRevision(this.layout().sdk, "emulator", this.x);
  }

  protected async helperApks(): Promise<string[]> {
    const pkg = posix.join(this.layout().tools, "node_modules", "agent-device", "android");
    const apks: string[] = [];
    for (const helper of ["snapshot-helper", "ime-helper"]) {
      const dir = posix.join(pkg, helper, "dist");
      for (const file of await this.x.list(dir).catch(() => [] as string[])) if (file.endsWith(".apk")) apks.push(posix.join(dir, file));
    }
    return apks;
  }

  protected async ensureHub(): Promise<void> {
    const layout = this.layout();
    const launcher = posix.join(layout.devices, "hub-launcher.mjs");
    const text = readFileSync(HUB_LAUNCHER, "utf8");
    if ((await this.x.readText(launcher)) !== text) await this.x.writeText(launcher, text, { mode: 0o600 });
    this.hub ??= new HubSupervisor({
      nodePath: this.nodePath(),
      cli: () => posix.join(layout.tools, "node_modules", "expo-device-hub", "dist", "server", "cli.mjs"),
      env: this.env!,
      hubStateDir: layout.hubState,
      logPath: posix.join(layout.logs, "hub.log"),
      marker: this.marker(),
      persist: async (record) => {
        this.hubRecord = record;
        await this.persistState();
      },
      onChange: () => this.emitChange(),
      logger: this.deps.logger,
      executor: this.x,
      launcher,
      endpoint: async (port) => {
        const forward = await this.link().forwardToHost(port);
        return { origin: `http://127.0.0.1:${forward.hostPort}`, close: () => forward.close() };
      }
    });
    if (this.hub.status() === "running") return;
    if (this.hubRecord && (await this.hub.attach(this.hubRecord))) return;
    await this.hub.start();
  }

  protected async ensureAgentDevice(signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    this.agent ??= new AgentDeviceDaemon({
      exec: this.x.exec,
      nodePath: this.nodePath(),
      entry: () => posix.join(layout.tools, "node_modules", "agent-device", "bin", "agent-device.mjs"),
      env: this.env!,
      stateDir: layout.agentDeviceState,
      configPath: boxAgentDeviceConfigPath(this.deps.appDir, this.id),
      logger: this.deps.logger,
      executor: this.x,
      endpoint: async (port) => {
        await this.agentForward?.close().catch(() => undefined);
        this.agentForward = await this.link().forwardToHost(port);
        return `http://127.0.0.1:${this.agentForward.hostPort}`;
      }
    });
    await this.agent.ensure(signal);
  }

  /** Reattach to what the box's state file records (a daemon restart, a dropped link): keep what a live lease holds, stop the rest. */
  protected async reattach(): Promise<void> {
    const layout = this.layout();
    const state = parseHostState((await this.x.readText(layout.stateFile)) ?? "");
    this.stateExtra = state.extra;
    const marker = this.marker();
    const ours = new Set<number>();
    for (const emulator of state.emulators) if (await verifyEmulator(this.x, emulator.pid, marker, emulator.startTicks)) ours.add(emulator.pid);
    const launcher = posix.join(layout.devices, "hub-launcher.mjs");
    if (state.hub && (await processMatches(state.hub.pid, marker, [launcher], this.x))) ours.add(state.hub.pid);
    const live = new Set(this.deps.activeLeases().map((lease) => lease.id));
    const plan = planReattach(state, ours, live);
    // One to stop stays recorded until it is stopped: a link lost meanwhile leaves it to the next prepare.
    for (const emulator of [...plan.keep, ...plan.reap]) if (!this.emulators.has(emulator.serial)) this.emulators.set(emulator.serial, emulator);
    for (const emulator of plan.forget) this.emulators.delete(emulator.serial);
    if (plan.keep.length > 0) this.deps.logger.info(`[devices] ${this.id}: reattached to ${plan.keep.length} running emulator(s)`);
    if (this.hub?.status() !== "running") this.hubRecord = plan.hub === "reattach" ? state.hub : null;
    await this.persistState();
    for (const emulator of plan.reap) {
      this.deps.logger.info(`[devices] ${this.id}: stopping ${emulator.serial} (${emulator.profile}): no lease holds it`);
      await this.stopRecord(emulator).catch(() => undefined);
    }
  }

  // -------------------------------------------------------------------------
  // Devices
  // -------------------------------------------------------------------------

  async listDevices(): Promise<DeviceSummary[]> {
    const devices: DeviceSummary[] = [];
    if (this.layoutValue && this.deps.connection()?.connected) {
      for (const profile of this.profiles()) {
        if ((await boxAvdState(this.x, this.layoutValue.avd, profile)) === "missing") continue;
        const name = avdName(profile.id);
        devices.push({ key: deviceKey(this.id, name), hostId: this.id, id: name, platform: "android", name: profile.label, osVersion: profile.os, profile: profile.id, booted: false, leaseId: null });
      }
    }
    for (const record of this.emulators.values()) {
      if (record.golden) continue;
      const profile = deviceProfile(record.profile);
      devices.push({
        key: deviceKey(this.id, record.serial),
        hostId: this.id,
        id: record.serial,
        platform: "android",
        name: profile?.label ?? record.avd,
        osVersion: profile?.os ?? "Android",
        profile: record.profile,
        booted: true,
        leaseId: record.leaseId
      });
    }
    return devices;
  }

  boot(request: DeviceBootRequest, signal: AbortSignal, onProgress?: (progress: DeviceHostProgress) => void): Promise<DeviceBootResult> {
    if (this.tearingDown) return Promise.reject(new DeviceError("UNAVAILABLE", `${this.label} is being turned off.`));
    const run = this.bootNow(request, signal, onProgress);
    this.inFlight.add(run);
    void run.then(
      () => this.inFlight.delete(run),
      () => this.inFlight.delete(run)
    );
    return run;
  }

  /** One emulator launch to `sys.boot_completed`; on failure nothing of it keeps running. */
  protected async launch(
    profile: DeviceProfile,
    leaseId: string,
    launch: Pick<EmulatorLaunch, "gpu" | "snapshot" | "coldBoot">,
    signal: AbortSignal,
    progress: (step: string, label: string) => void
  ): Promise<EmulatorRecord> {
    const layout = this.layout();
    const env = this.env!;
    const marker = this.marker();
    const ports = await this.reservePorts(true);
    const serial = serialOf(ports.consolePort);
    const logPath = posix.join(layout.logs, `${serial}.log`);
    let record: EmulatorRecord | null = null;
    let pgid: number | null = null;
    try {
      for (const path of this.logFiles(logPath)) await this.x.remove(path);
      pgid = (
        await spawnEmulator({
          sdk: layout.sdk,
          env: this.launchEnv(launch.gpu),
          kvm: this.kvmMode(),
          launch: { avd: avdName(profile.id), consolePort: ports.consolePort, grpcPort: ports.grpcPort, ...launch },
          logPath,
          executor: this.x
        })
      ).pgid;
      let pid: number | null = null;
      for (let tries = 0; tries < 100 && pid === null; tries++) {
        pid = await findQemuPid(pgid, this.x);
        if (pid === null) {
          if (!(await this.x.procStat(pgid))) break;
          await delay(this.timing.pidPollMs, signal);
        }
      }
      if (pid === null) throw new Error(`the emulator exited at start (log: ${logPath})`);
      const startTicks = (await this.x.procStat(pid))?.startTicks;
      record = {
        serial,
        pid,
        pgid,
        ...(startTicks !== undefined ? { startTicks } : {}),
        consolePort: ports.consolePort,
        grpcPort: ports.grpcPort,
        profile: profile.id,
        avd: avdName(profile.id),
        leaseId,
        golden: false,
        startedAt: new Date().toISOString(),
        logPath
      };
      this.emulators.set(serial, record);
      ports.release();
      await this.persistState();
      this.emitChange();
      progress("wait-boot", `Waiting for ${profile.label} to boot`);
      const qemu = pid;
      const identity = startTicks ?? null;
      await waitForBootCompleted({
        exec: this.x.exec,
        adb: adbPath(layout.sdk),
        env,
        serial,
        alive: async () => (await verifyEmulator(this.x, qemu, marker, identity)) !== null,
        failed: async () => emulatorLogFailure(await this.emulatorLog(logPath)),
        signal,
        timeoutMs: this.timing.bootMs
      });
      await this.x.exec(adbPath(layout.sdk), ["-s", serial, "shell", LEASE_BOOT_SCRIPT], { env, timeoutMs: 30_000 });
      return record;
    } catch (error) {
      ports.release();
      if (record) await this.stopRecord(record).catch(() => undefined);
      else if (pgid !== null) await signalLauncher(this.x, pgid, marker, "SIGKILL").catch(() => false);
      this.emitChange();
      throw error;
    }
  }

  protected attachExisting(request: DeviceBootRequest): DeviceBootResult {
    const record = this.emulators.get(request.deviceId!);
    if (!record || record.golden || (record.leaseId !== null && record.leaseId !== request.leaseId) || request.fresh) {
      throw new DeviceError(DEVICE_ERROR_CODES.DEVICE_NOT_FOUND, `${request.deviceId} is not a free emulator on ${this.label}. Open a new device instead.`);
    }
    record.leaseId = request.leaseId;
    void this.persistState();
    this.emitChange();
    const profile = deviceProfile(record.profile);
    return { deviceId: record.serial, name: profile?.label ?? record.avd, osVersion: profile?.os ?? "Android", stream: { kind: "serve-emu", deviceParam: record.serial } };
  }

  async shutdown(deviceId: string): Promise<void> {
    const record = this.emulators.get(deviceId);
    if (record) await this.stopRecord(record);
  }

  async release(lease: StoredDeviceLease, _options?: { shutdown: boolean }): Promise<void> {
    // Every lease's emulator is a read-only instance made for it: it always goes. Unreachable: the
    // next prepare reaps it (no live lease holds it then).
    if (lease.deviceId === null || !this.deps.connection()?.connected) return;
    // Only the emulator booted for THIS lease: a lost lease's serial may name a golden boot now.
    const record = this.emulators.get(lease.deviceId);
    if (!record || record.golden || record.leaseId !== lease.id) return;
    await this.stopRecord(record);
  }

  private async stopRecord(record: EmulatorRecord): Promise<void> {
    const layout = this.layout();
    const how = await stopEmulator({
      exec: this.x.exec,
      adb: adbPath(layout.sdk),
      env: this.env!,
      serial: record.serial,
      pid: record.pid,
      pgid: record.pgid,
      marker: this.marker(),
      startTicks: record.startTicks ?? null,
      executor: this.x
    });
    if (how === "sigkill") this.deps.logger.warn(`[devices] ${record.serial} on ${this.id} needed a forced stop`);
    // `record` may be the state file's copy of the one held here.
    if (this.emulators.get(record.serial)?.pid === record.pid) this.emulators.delete(record.serial);
    if (this.viewers.delete(record.serial)) this.hub?.setViewers([...this.viewers.values()].reduce((sum, n) => sum + n, 0));
    await this.persistState();
    this.emitChange();
  }

  async run(command: "simctl" | "adb", args: readonly string[], options: { signal?: AbortSignal; timeoutMs?: number } = {}): Promise<DeviceCommandResult> {
    if (command !== "adb") throw new DeviceError("INVALID_ARGUMENT", `${this.label} runs Android emulators: there is no ${command} there.`);
    this.requireLink();
    if (!this.layoutValue || !this.env) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} is not ready yet.`);
    const result = await this.x.exec(adbPath(this.layoutValue.sdk), args, { env: this.env, timeoutMs: options.timeoutMs ?? COMMAND_MS, ...(options.signal ? { signal: options.signal } : {}) });
    if (result.exitCode === -1) throw new DeviceError("UNAVAILABLE", `adb could not run on ${this.label}: ${lastLine(result)}`);
    return { exitCode: result.exitCode, stdout: result.stdout, stderr: result.stderr };
  }

  async uploadFile(stream: Readable, name: string, signal?: AbortSignal): Promise<{ path: string }> {
    const link = this.requireLink();
    const safe = posix.basename(name).replace(/[^A-Za-z0-9._-]/g, "_").replace(/^\.+/, "").slice(0, 120) || "upload";
    const path = posix.join(this.layout().uploads, randomUUID(), safe);
    await link.writeFile(path, stream, { mkdirs: true, mode: 0o600 });
    signal?.throwIfAborted();
    return { path };
  }

  // -------------------------------------------------------------------------
  // Lifecycle (the factory calls these)
  // -------------------------------------------------------------------------

  /** The machine's link came back or dropped, or its record changed. A drop forgets the forwards (the hub and devices keep running there). */
  linkChanged(): void {
    if (!this.deps.connection()?.connected && this.phase === "ready") {
      void this.hub?.forget();
      this.agent?.forget();
      void this.agentForward?.close().catch(() => undefined);
      this.agentForward = null;
      this.phase = "pending";
    }
    this.emitChange();
  }

  /** Idle: stop the hub and the agent-device daemon there (the next prepare starts them). */
  async stopHelpers(): Promise<void> {
    await this.stopPreparing();
    await this.deps.directGate?.stop();
    await this.hub?.stop().catch(() => undefined);
    await this.agent?.stop().catch(() => undefined);
    await this.agentForward?.close().catch(() => undefined);
    this.agentForward = null;
    this.stopTimers();
    this.setPhase("stopped", null);
  }

  /** The plugin or Android went off: no new boot; boots in flight end (bounded); every emulator and helper in the box stops. */
  async teardown(): Promise<void> {
    this.tearingDown = true;
    await this.stopPreparing();
    if (this.inFlight.size > 0) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([Promise.allSettled([...this.inFlight]), new Promise<void>((resolve) => (timer = setTimeout(resolve, TEARDOWN_WAIT_MS)))]);
      clearTimeout(timer);
    }
    if (this.deps.connection()?.connected && this.layoutValue && this.env) {
      for (const record of [...this.emulators.values()]) await this.stopRecord(record).catch((error) => this.deps.logger.warn(`[devices] stopping ${record.serial} on ${this.id} failed`, errorText(error)));
      await this.stopHelpers();
      await this.x.exec(adbPath(this.layoutValue.sdk), ["kill-server"], { env: this.env, timeoutMs: this.timing.killServerMs }).catch(() => undefined);
    }
    await this.dispose();
  }

  onChange(listener: () => void): () => void {
    this.events.on("change", listener);
    return () => void this.events.off("change", listener);
  }

  /** Stop watching: the hub, agent-device and emulators keep running in the box (a restart reattaches). */
  async dispose(): Promise<void> {
    this.disposed = true;
    await this.stopPreparing();
    this.stopTimers();
    await this.deps.directGate?.dispose();
    await this.hub?.forget().catch(() => undefined);
    this.agent?.forget();
    await this.agentForward?.close().catch(() => undefined);
    this.agentForward = null;
    await removeAgentDeviceConfig(boxAgentDeviceConfigPath(this.deps.appDir, this.id)).catch(() => undefined);
    await this.stateWrites;
    this.events.removeAllListeners();
  }

  // -------------------------------------------------------------------------
  // Internals
  // -------------------------------------------------------------------------

  protected link(): BoxConnection {
    const link = this.deps.connection();
    if (!link) throw new Error(`${this.label} has never connected`);
    return link;
  }

  protected layout(): AndroidLayout {
    if (!this.layoutValue) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} is not prepared yet.`);
    return this.layoutValue;
  }

  protected marker(): { key: string; value: string } {
    return appdirMarker(this.layout());
  }

  protected profiles(): DeviceProfile[] {
    return this.deps.settings().android.profiles.flatMap((id) => {
      const profile = deviceProfile(id);
      return profile && profile.platform === "android" ? [this.hostProfile(profile)] : [];
    });
  }

  protected instancesOf(profileId: string): number {
    return [...this.emulators.values()].filter((record) => record.profile === profileId).length;
  }

  protected leasedCount(): number {
    return [...this.emulators.values()].filter((record) => record.leaseId !== null && !record.golden).length;
  }

  private requireLink(): BoxConnection {
    const link = this.deps.connection();
    if (!link?.connected) throw new DeviceError("UNAVAILABLE", `${this.label} is unreachable right now; its devices keep running. Try again shortly.`);
    return link;
  }

  protected requireReady(): void {
    this.requireLink();
    if (this.phase !== "ready" || !this.env) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} is not ready yet (${this.state().detail ?? this.state().status}).`);
  }

  /** A lease's slot is free (checked again under the port queue: {@link reservePorts}). */
  protected requireRoom(): void {
    const total = this.capacityTotal();
    if (this.leasedCount() + this.reserved.size >= total) {
      throw new DeviceError("DEVICE_CAPACITY", `${this.label} runs ${this.leasedCount()} of at most ${this.capacityLimit(total)}. Release a device first.`);
    }
  }

  /** One allocation at a time; a lease's slot is re-checked against capacity in the same queue. */
  protected reservePorts(forLease = false): Promise<{ consolePort: number; grpcPort: number; release(): void }> {
    return this.queue.run(" ports", async () => {
      if (forLease) this.requireRoom();
      const taken = await listening(() => this.x.tcpRows());
      const own = new Set<number>([...this.reserved, ...[...this.emulators.values()].map((record) => record.consolePort)]);
      const ports = await allocateEmulatorPorts(own, async (port) => !taken.has(port));
      if (!ports) throw new DeviceError("DEVICE_CAPACITY", `No free emulator port (5554–5682) is left on ${this.label}.`);
      this.reserved.add(ports.consolePort);
      let released = false;
      return {
        ...ports,
        release: () => {
          if (released) return;
          released = true;
          this.reserved.delete(ports.consolePort);
        }
      };
    });
  }

  protected persistState(): Promise<void> {
    if (!this.layoutValue) return this.stateWrites;
    const file = this.layoutValue.stateFile;
    const write = async () => {
      const text = serializeHostState({ ...emptyHostState(), hub: this.hubRecord, emulators: [...this.emulators.values()], extra: this.stateExtra });
      await this.x.writeText(file, text, { mode: 0o600 });
    };
    this.stateWrites = this.stateWrites.then(write, write).catch((error) => this.deps.logger.warn(`[devices] writing ${this.id}'s state file failed`, errorText(error)));
    return this.stateWrites;
  }

  /** The checks of the hub and the agent-device pair. */
  protected helperChecks(): DeviceReadinessCheck[] {
    const hubOk = this.hub?.status() === "running";
    const agentOk = this.agent?.configPath() != null;
    return [
      { id: "tool:agent-device-local", label: "agent-device on this machine", state: this.localCli ? "ok" : "missing", detail: this.localCli ? DEVICE_TOOL_VERSIONS["agent-device"] : "Not installed", fixActionId: FIX_ACTIONS.sdk },
      { id: "hub", label: "Device hub", state: hubOk ? "ok" : "missing", detail: hubOk ? "Running" : (this.hub?.detail() ?? "Not running"), fixActionId: FIX_ACTIONS.sdk },
      { id: "agent-device", label: "agent-device daemon", state: agentOk ? "ok" : "missing", detail: agentOk ? "Running" : (this.agent?.error() ?? "Not running"), fixActionId: FIX_ACTIONS.sdk }
    ];
  }

  protected startTimers(): void {
    if (this.timers.length > 0) return;
    this.timers.push(
      setInterval(() => void this.sample(), this.timing.sampleMs),
      setInterval(() => void this.checkAgentDevice(), AGENT_CHECK_MS)
    );
    for (const timer of this.timers) timer.unref?.();
  }

  private stopTimers(): void {
    for (const timer of this.timers.splice(0)) clearInterval(timer);
  }

  protected async sample(): Promise<void> {
    if (!this.deps.connection()?.connected) return;
    // A check that got no answer (the link dropped) says nothing about an emulator: the next sample asks again.
    await this.dropDead().catch((error) => this.deps.logger.warn(`[devices] checking the running emulators on ${this.id} failed`, errorText(error)));
    const before = this.capacity().total;
    const memory = await this.x.memAvailable().catch(() => null);
    if (memory !== null) {
      this.memAvailable = memory;
      this.sampledAt = new Date().toISOString();
    }
    if (this.capacity().total !== before) this.emitChange();
  }

  /** An emulator that died by itself frees its slot, and its lease becomes lost: `listDevices` no longer has it. */
  private async dropDead(): Promise<void> {
    for (const record of [...this.emulators.values()]) {
      // A golden boot watches its own process.
      if (record.golden || (await verifyEmulator(this.x, record.pid, this.marker(), record.startTicks)) || this.emulators.get(record.serial) !== record) continue;
      this.deps.logger.warn(`[devices] ${record.serial} (${record.profile}) on ${this.id} is no longer running (log: ${record.logPath})`);
      await this.stopRecord(record);
    }
  }

  private async checkAgentDevice(): Promise<void> {
    if (this.disposed || this.phase !== "ready" || !this.agent || !this.deps.connection()?.connected) return;
    if (await this.agent.check()) return;
    await this.agent.ensure().catch(() => undefined);
    this.emitChange();
  }

  protected setPhase(phase: Phase, detail: string | null): void {
    if (this.disposed) return;
    const changed = phase !== this.phase || detail !== this.detail;
    this.phase = phase;
    this.detail = detail;
    if (changed) this.emitChange();
  }

  protected setDetail(detail: string): void {
    this.detail = detail;
    this.emitChange();
  }

  protected step(step: string, label: string, state: DeviceHostProgress["state"], percent: number, detail?: string): void {
    this.emitProgress({ step, label, state, percent, ...(detail !== undefined ? { detail } : {}) });
  }

  protected emitProgress(progress: DeviceHostProgress): void {
    for (const listener of [...this.progressListeners]) listener(progress);
  }

  protected emitChange(): void {
    if (!this.disposed) this.events.emit("change");
  }
}

/** The checks a step works on, for steps whose checks do not start with its name. */
const STEP_CHECKS: Record<string, (id: string) => boolean> = {
  tools: (id) => id === "tool:expo-device-hub" || id === "tool:agent-device",
  "android-sdk": (id) => id === "android-sdk" || id === "system-image",
  avds: (id) => id.startsWith("avd:")
};

/** The checks of what is being worked on now read `working`. */
export function markWorking(checks: DeviceReadinessCheck[], step: string | null): DeviceReadinessCheck[] {
  if (step === null) return checks;
  const worksOn = STEP_CHECKS[step] ?? ((id: string) => id.startsWith(step));
  return checks.map((check) => (worksOn(check.id) ? { ...check, state: "working" } : check));
}

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
