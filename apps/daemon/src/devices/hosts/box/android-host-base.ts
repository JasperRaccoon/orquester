/**
 * What the Android device hosts on another machine share (`android-host.ts` for Linux and an Apple
 * Silicon Mac, `win32-android-host.ts` for Windows): reattaching to what runs there, the hub and the
 * agent-device daemon with their forwards, emulator launches and stops, the capacity gate, the
 * machine's state file, and phase, progress and timers. A host adds its probe, its installs, its
 * GPU modes and what a lease boots with ({@link BoxAndroidHostBase.prepareSteps}, `ensureGolden`, `launchLease`).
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
import { avdHardware, avdName } from "../../android/avd-config.ts";
import { allocateEmulatorPorts, emulatorLogFailure, findQemuPid, type KvmMode, serialOf, signalLauncher, spawnEmulator, stopEmulator, verifyEmulator, waitForBootCompleted, type EmulatorLaunch } from "../../android/emulator.ts";
import { appdirMarker, type AndroidLayout } from "../../android/env.ts";
import { lastLine } from "../../android/exec.ts";
import type { DeviceExecutor } from "../../android/executor.ts";
import { createGoldenSnapshot, type GoldenDeps, LEASE_BOOT_SCRIPT } from "../../android/golden.ts";
import { HUB_LAUNCHER, HubSupervisor } from "../../android/hub.ts";
import { delay, processMatches } from "../../android/procs.ts";
import { FIX_ACTIONS } from "../../android/readiness.ts";
import { emptyHostState, type EmulatorRecord, type HostStateFile, type HubRecord, parseHostState, planReattach, serializeHostState } from "../../android/state.ts";
import type { DirectStreamGate } from "../../direct/machine-gate.ts";
import { DeviceError, errorText, isDeviceError } from "../../errors.ts";
import type { AgentDeviceCommand, DeviceBootRequest, DeviceBootResult, DeviceCommandResult, DeviceHost, DeviceHostProgress, DeviceHostState } from "../../host.ts";
import { adbPath, avdDir, packageRevision, profileHash, readAvdMarker } from "../../toolchain/android-sdk.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { SCRCPY_SERVER, scrcpyJarPath } from "../../toolchain/npm-tools.ts";
import { boxAgentDeviceConfigPath, removeAgentDeviceConfig } from "./agent-device-config.ts";
import { listening } from "./android-executor.ts";
import { BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT, boxAvdState, type BoxGolden, type BoxGoldenMarker, profileAbi, screenOfConfig } from "./android-remote.ts";
import { ensureLocalAgentDevice, localAgentDeviceEntry } from "./local-agent-device.ts";
import { installedToolVersion } from "./remote.ts";
import type { MachineDeviceLoad } from "./shared-load.ts";

const COMMAND_MS = 2 * 60_000;
const AGENT_CHECK_MS = 30_000;
/** A teardown's wait for boots in flight. */
const TEARDOWN_WAIT_MS = 2 * 60_000;

/** The deadlines and intervals that differ per host. */
interface BoxAndroidHostTiming {
  /** A lease's boot to `sys.boot_completed`. */
  bootMs: number;
  /** A golden snapshot's cold boot (per GPU mode tried). */
  goldenBootMs: number;
  /** `adb start-server`. */
  startServerMs: number;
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

/** Reports a launch's step under way. */
export type LaunchProgress = (step: string, label: string) => void;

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
  /** What the status and progress texts call it. */
  protected abstract readonly place: "host" | "machine";
  /** The memory one emulator holds. */
  protected abstract readonly emulatorBytes: number;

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
  abstract pool(): DeviceHostPoolInfo | null;
  abstract destroy(): Promise<void>;

  /** The probe, the installs and the first profile's golden snapshot; the hub and agent-device follow ({@link runPrepare}). */
  protected abstract prepareSteps(signal: AbortSignal): Promise<void>;
  /** The profile's usable golden snapshot, made now when missing; null when it cannot be made now: the lease then boots cold. */
  protected abstract ensureGolden(profile: DeviceProfile, signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<BoxGolden | null>;
  /** Launch a lease's emulator from `golden`, or cold. */
  protected abstract launchLease(profile: DeviceProfile, golden: BoxGolden | null, leaseId: string, signal: AbortSignal, progress: LaunchProgress): Promise<EmulatorRecord>;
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

  /** The hub runs: start what goes with it. */
  protected hubStarted(): void {}

  /** Read the installed parts of readiness again. */
  protected async refreshStatus(): Promise<void> {}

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

  /** What this host's emulators hold of the machine now (its active leases, booting ones too). */
  deviceLoad(): MachineDeviceLoad {
    const devices = Math.max(this.deps.activeLeases().length, this.leasedCount());
    return { devices, bytes: devices * this.emulatorBytes };
  }

  /** The state while the machine is there and connected. */
  protected phaseState(): DeviceHostState {
    switch (this.phase) {
      case "pending":
        return { status: "starting", detail: `Connecting to the ${this.place}…` };
      case "preparing":
        return { status: "starting", detail: this.detail ?? `Preparing the ${this.place}…` };
      case "ready": {
        const total = this.capacity().total;
        return { status: "ready", detail: `Up to ${total} Android device${total === 1 ? "" : "s"} at once.` };
      }
      case "needs-setup":
        return { status: "needs-setup", detail: this.detail };
      case "stopped":
        return { status: "needs-setup", detail: "Idle: its device helpers start again when a device is opened." };
      case "failed":
        return { status: "failed", detail: this.detail };
    }
  }

  box(): DeviceHostBoxInfo | null {
    const record = this.deps.record();
    if (!record) return null;
    return {
      boxId: record.id,
      provider: record.provider,
      hourlyUsd: record.provider === "byo" ? 0 : (record.hourlyUsd ?? null),
      startedAt: record.readyAt ?? record.createdAt,
      deadlineAt: record.deadlineAt ?? null
    };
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

  private async runPrepare(signal: AbortSignal): Promise<void> {
    this.setPhase("preparing", `Checking the ${this.place}…`);
    try {
      await this.prepareSteps(signal);

      this.working = "hub";
      this.step("hub", "Starting the device hub", "running", 82);
      this.setDetail("Starting the device hub…");
      await this.x.exec(adbPath(this.layout().sdk), ["start-server"], { env: this.env!, timeoutMs: this.timing.startServerMs });
      await this.ensureHub();
      this.hubStarted();
      this.step("hub", "Starting the device hub", "done", 88);

      this.working = "agent-device";
      this.step("agent-device", "Starting agent-device", "running", 90);
      this.setDetail("Starting agent-device…");
      await this.ensureAgentDevice(signal);
      this.step("agent-device", "Starting agent-device", "done", 94);

      this.working = "tool:agent-device-local";
      this.step("tool:agent-device-local", "agent-device on this machine", "running", 95);
      this.localCli = await ensureLocalAgentDevice({ appDir: this.deps.appDir, ...(this.deps.toolchain ? { toolchain: this.deps.toolchain } : {}), signal }).catch((error: unknown) => {
        throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `Installing agent-device on this machine failed: ${errorText(error)}`);
      });
      this.step("tool:agent-device-local", "agent-device on this machine", "done", 98);

      this.working = null;
      await this.refreshStatus();
      await this.sample();
      signal.throwIfAborted();
      this.startTimers();
      this.checkedAt = new Date().toISOString();
      this.setPhase("ready", null);
      this.emitProgress({ step: "ready", label: "Ready", state: "done", percent: 100 });
    } catch (error) {
      const failedCheck = this.working;
      this.working = null;
      this.checkedAt = new Date().toISOString();
      if (signal.aborted) {
        this.setPhase("needs-setup", `Preparing the ${this.place} was cancelled.`);
        throw isDeviceError(signal.reason) ? signal.reason : error;
      }
      const message = isDeviceError(error) ? error.message : `Preparing ${this.label} failed: ${errorText(error)}`;
      if (failedCheck) this.emitProgress({ step: failedCheck, label: failedCheck, state: "failed", detail: message });
      this.deps.logger.warn(`[devices] preparing ${this.id} failed: ${message}`);
      // What stopped at a check can be fixed (by a fix action or the owner) and tried again.
      this.setPhase(failedCheck !== null ? "needs-setup" : "failed", message);
      throw isDeviceError(error) ? error : new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, message);
    }
  }

  /** The golden snapshot of the first profile, so its first lease boots fast. */
  protected async prepareGolden(first: DeviceProfile, signal: AbortSignal): Promise<BoxGolden | null> {
    this.working = "golden";
    const label = `Preparing ${first.label} for first use`;
    this.step("golden", label, "running", 60);
    const golden = await this.ensureGolden(first, signal, (progress) => this.emitProgress({ ...progress, step: "golden", percent: 60 }));
    this.step("golden", label, "done", 80, golden ? `${golden.source === "cache" ? "From the cache" : "Made here"} (GPU ${golden.gpu})` : "Later");
    return golden;
  }

  /** The hub's scrcpy-server jar, pinned (a restored cache may lack it; the hub would fetch it on first stream). */
  protected async seedScrcpyServer(signal: AbortSignal): Promise<void> {
    const jar = scrcpyJarPath(this.layout().tools);
    if (await this.x.exists(jar)) return;
    await this.x.download(SCRCPY_SERVER, jar, { signal }).catch((error) => this.deps.logger.warn(`[devices] seeding scrcpy-server on ${this.id} failed (the hub fetches it on first stream)`, errorText(error)));
  }

  /** One golden boot of `profile` with `gpu`; `checkRender` checks what a hardware mode draws. */
  protected async makeGolden(profile: DeviceProfile, gpu: string, checkRender: GoldenDeps["checkRender"], signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<void> {
    const layout = this.layout();
    const deviceDensity = (await readAvdMarker(layout.avd, profile.id, this.x))?.deviceDensity;
    await createGoldenSnapshot(
      profile,
      {
        exec: this.x.exec,
        sdk: layout.sdk,
        avdHome: layout.avd,
        logs: layout.logs,
        env: this.launchEnv(gpu),
        kvm: this.kvmMode(),
        reservePorts: () => this.reservePorts(),
        track: async (record) => {
          this.emulators.set(record.serial, { ...record, profile: profile.id, avd: avdName(profile.id), leaseId: null, golden: true, startedAt: new Date().toISOString() });
          await this.persistState();
        },
        untrack: async (serial) => {
          this.emulators.delete(serial);
          await this.persistState();
        },
        helperApks: await this.helperApks(),
        logger: this.deps.logger,
        marker: this.marker(),
        executor: this.x,
        gpu,
        snapshotName: BOX_GOLDEN_SNAPSHOT,
        bootTimeoutMs: this.timing.goldenBootMs,
        density: avdHardware(profile).density,
        ...(deviceDensity ? { cutoutDensity: deviceDensity } : {}),
        ...(checkRender ? { checkRender } : {})
      },
      signal,
      onProgress
    );
  }

  /** Records the golden snapshot just made with `gpu` beside its AVD. */
  protected async writeGoldenMarker(profile: DeviceProfile, gpu: string, emulatorRevision: string | null): Promise<BoxGolden> {
    const abi = profileAbi(profile);
    const marker: BoxGoldenMarker = { snapshot: BOX_GOLDEN_SNAPSHOT, gpu, configHash: profileHash(profile), emulatorRevision, createdAt: new Date().toISOString(), ...(abi !== "x86_64" ? { abi } : {}) };
    await this.x.writeText(posix.join(avdDir(this.layout().avd, profile.id), BOX_GOLDEN_MARKER), `${JSON.stringify(marker)}\n`);
    return { snapshot: BOX_GOLDEN_SNAPSHOT, gpu, source: "built" };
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

  private async bootNow(request: DeviceBootRequest, signal: AbortSignal, onProgress?: (progress: DeviceHostProgress) => void): Promise<DeviceBootResult> {
    const progress = (step: string, label: string) => onProgress?.({ step, label, state: "running" });
    const profile = this.hostProfile(request.profile);
    if (profile.platform !== "android") throw new DeviceError("INVALID_ARGUMENT", `${this.label} runs Android emulators: ${profile.label} is not one.`);
    this.requireReady();
    if (request.deviceId !== undefined) return this.attachExisting(request);
    this.requireRoom();
    let golden: BoxGolden | null;
    try {
      progress("prepare-device", `Preparing ${profile.label}`);
      golden = await this.ensureGolden(profile, signal, (p) => onProgress?.({ ...p, step: "prepare-device" }));
    } catch (error) {
      if (signal.aborted) throw new DeviceError("CANCELLED", "The device was released before it finished starting.");
      if (isDeviceError(error)) throw error;
      this.deps.logger.warn(`[devices] preparing ${profile.id} on ${this.id} failed: ${errorText(error)}`);
      throw new DeviceError("UNAVAILABLE", `Preparing ${profile.label} for first use failed. Try again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).`);
    }
    signal.throwIfAborted();
    progress("start-device", `Starting ${profile.label}`);
    let record: EmulatorRecord;
    try {
      record = await this.launchLease(profile, golden, request.leaseId, signal, progress);
    } catch (error) {
      if (signal.aborted) throw new DeviceError("CANCELLED", "The device was released before it finished starting.");
      if (isDeviceError(error)) throw error;
      this.deps.logger.warn(`[devices] ${profile.id} on ${this.id} did not boot: ${errorText(error)}`);
      throw new DeviceError("UNAVAILABLE", `${profile.label} did not start. Try opening it again; if it keeps failing, ask the owner to check Settings → Devices (the daemon log has the details).`);
    }
    // The device runs: a link lost here only leaves its screen unnamed.
    const config = await this.x.readText(posix.join(avdDir(this.layout().avd, profile.id), "config.ini")).catch(() => null);
    const screen = screenOfConfig(config ?? "");
    return {
      deviceId: record.serial,
      name: profile.label,
      osVersion: profile.os,
      ...(screen ? { screen } : {}),
      stream: { kind: "serve-emu", deviceParam: record.serial }
    };
  }

  /** One emulator launch to `sys.boot_completed`; on failure nothing of it keeps running. */
  protected async launch(
    profile: DeviceProfile,
    leaseId: string,
    launch: Pick<EmulatorLaunch, "gpu" | "snapshot" | "coldBoot">,
    signal: AbortSignal,
    progress: LaunchProgress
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
