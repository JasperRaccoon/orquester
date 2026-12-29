/**
 * One Linux box device host running Android emulators: a rented Blacksmith
 * x64 Linux runner (`kind: "box"`, box purpose `device-host`, its `devices` setup step) or an
 * owner's own Linux machine with KVM marked for devices (`kind: "byo"`). The same Android modules
 * as the local host (`../../android/*`, `../../toolchain/android-sdk.ts`) run in the box through its
 * {@link DeviceExecutor} (`android-executor.ts`: `BoxConnection` exec, `setsid` detached processes
 * with log files, files, `/proc`).
 *
 * Preparing ({@link BoxAndroidHost.prepare}; idempotent, reuses what runs):
 * 1. probe (Node ≥ 22, KVM — the record's `kvm: false` or no usable `/dev/kvm` fails at once —,
 *    ffmpeg, Java, sudo); reattach to what the box's state file (`android-host.json`) records;
 * 2. ffmpeg with libx264 (`sudo apt-get install` when missing and sudo works);
 * 3. the pinned tools in the box (from the shipped lockfile; skipped when the cache restored them);
 * 4. the SDK, system image and the profiles' AVDs (skipped when the cache restored them);
 * 5. the first profile's golden snapshot `orq-golden` (the cache's, or made here: cold boot, settle,
 *    guest settings, dp cutout, named save; GPU modes tried in order, the working one recorded — an
 *    own machine with a usable GPU and an X display it can open tries `-gpu host` first (launched
 *    with that `DISPLAY`), and a `host` boot that fails, renders in software or draws a blank
 *    screen while a software mode works is remembered in `android-host.json` for that GPU and
 *    emulator, so later goldens go straight to those);
 * 6. the hub (detached through `hub-launcher.mjs`, uploaded; `--require-token`, the token read
 *    from its 0600 state file in the box, never argv or logs) and the agent-device daemon, both
 *    forwarded to this machine; the local 0600 `--config`; agent-device on this machine.
 *
 * Leases: a read-only instance of the profile's AVD from `orq-golden` with that snapshot's GPU mode
 * (cold boot when the snapshot does not load; a `host` snapshot boots cold in software when the X
 * display is gone or its renderer does not start), `sys.boot_completed`, then the lease boot settings;
 * `release` stops it (`adb emu kill` → signals, only to the verified process).
 *
 * An owner's Apple Silicon Mac (`os: "darwin"`, host `box:<boxId>:android` beside the Mac's iOS
 * host): the same steps with the Mac's parts (`android-darwin.ts`, `android-executor-darwin.ts`):
 * its own device root, `ps`/`netstat`/`vm_stat` and Node-detached processes instead of `/proc` and
 * `setsid`, Hypervisor.framework instead of KVM, the macOS cmdline-tools and arm64-v8a images, the
 * pinned ffmpeg and JRE when the Mac has none (no sudo), `-gpu host` first on its Metal GPU, and a
 * capacity that counts what the Mac's iOS simulators hold.
 */

import { posix } from "node:path";

import {
  ANDROID_SYSTEM_IMAGE,
  boxDeviceHostId,
  DEVICE_ERROR_CODES,
  DEVICE_PLATFORM_LABELS,
  type DeviceCapacity,
  type DeviceHostPoolInfo,
  type DeviceHostReadiness,
  type DeviceProfile,
  type DeviceReadinessCheck,
  type MachineProblem
} from "@orquester/api";

import { DEVICE_TOOL_VERSIONS } from "../../../boxes/github/device-cache.ts";
import type { KvmMode } from "../../android/emulator.ts";
import { adbServerPort, androidLayoutAt, buildAndroidEnv } from "../../android/env.ts";
import type { DeviceExecutor } from "../../android/executor.ts";
import { evaluateReadiness, FIX_ACTIONS, type ReadinessProbe } from "../../android/readiness.ts";
import type { EmulatorRecord } from "../../android/state.ts";
import { DeviceError, errorText, isDeviceError } from "../../errors.ts";
import type { DeviceDirectStream, DeviceHostProgress, DeviceHostState } from "../../host.ts";
import {
  acceptLicenses,
  adbPath,
  clearGolden,
  createAvd,
  installCmdlineTools,
  installSdkPackages,
  packageInstalledOn,
  SDK_PACKAGES,
  type SdkDeps
} from "../../toolchain/android-sdk.ts";
import { installMacFfmpeg, installMacJre } from "../../toolchain/macos.ts";
import { macAndroidBlocker, macAndroidCapacity, macAndroidCapacityBasis, macAndroidChecks, macAndroidRoot, macBaseEnv, macBasicsDetail, MAC_ANDROID_PROBE_SCRIPT, MAC_ANDROID_SYSTEM_IMAGE, type MacAndroidProbe, macProfile, macUncheckedChecks, parseMacAndroidProbe } from "./android-darwin.ts";
import { BoxAndroidHostBase, type BoxAndroidHostBaseDeps, type LaunchProgress, markWorking } from "./android-host-base.ts";
import { boxDarwinExecutor } from "./android-executor-darwin.ts";
import { boxExecutor } from "./android-executor.ts";
import {
  ANDROID_PROBE_SCRIPT,
  type AndroidBoxProbe,
  androidCapacityBasis,
  androidProbeProblems,
  BOX_EMULATOR_BYTES,
  boxAndroidCapacity,
  boxGpuModes,
  gpuSignature,
  FRAME_BYTES_SCRIPT,
  HOST_GPU_MODE,
  hostRenderProblem,
  usableHostGpu,
  boxAndroidRoot,
  boxAvdState,
  boxBaseEnv,
  type BoxAvdState,
  boxGolden,
  type BoxGolden,
  FFMPEG_INSTALL_SCRIPT,
  parseAndroidProbe
} from "./android-remote.ts";
import { NO_LOAD, type MachineDeviceLoad } from "./shared-load.ts";
import { unreachableProblem } from "./problems.ts";
import { DEADLINE_MARGIN_MS, provisioningDetail } from "./host.ts";
import { INSTALL_TOOLS_SCRIPT, outputTail, writeBoxToolLocks } from "./remote.ts";

/** Command and polling deadlines. */
const TIMING = {
  probeMs: 2 * 60_000,
  installMs: 15 * 60_000,
  /** The SDK and system image download and install. */
  sdkMs: 45 * 60_000,
  /** A lease's boot to `sys.boot_completed`. */
  bootMs: 5 * 60_000,
  /** A golden snapshot's cold boot (per GPU mode tried). */
  goldenBootMs: 4 * 60_000,
  startServerMs: 30_000,
  sampleMs: 15_000,
  pidPollMs: 300,
  killServerMs: 10_000
};

export interface BoxAndroidHostDeps extends BoxAndroidHostBaseDeps {
  kind: "box" | "byo";
  /** Rented hosts: destroy the box. */
  destroyBox?(): Promise<void>;
  /** The machine's OS: `darwin` is an owner's Apple Silicon Mac (arm64-v8a, Hypervisor.framework); absent: Linux. */
  os?: "linux" | "darwin";
  /** Its host id (absent: `box:<boxId>`; a Mac's Android host is `box:<boxId>:android`). */
  hostId?: string;
  /** What the machine's other device host holds now (a Mac's iOS simulators); absent: nothing else runs there. */
  siblingLoad?(): MachineDeviceLoad;
}

/** What prepare found restored (the device-host workflow restores the device caches before `orq-agent` starts). */
interface CacheFinding {
  tools: boolean;
  sdk: boolean;
  golden: boolean;
}

export class BoxAndroidHost extends BoxAndroidHostBase<BoxAndroidHostDeps> {
  readonly kind: "box" | "byo";

  protected readonly x: DeviceExecutor;
  protected readonly timing = TIMING;
  protected readonly place = "host";
  protected readonly emulatorBytes = BOX_EMULATOR_BYTES;
  private probe: AndroidBoxProbe | null = null;
  private readinessProbe: ReadinessProbe | null = null;
  private cache: CacheFinding | null = null;

  constructor(deps: BoxAndroidHostDeps) {
    super(deps, deps.hostId ?? boxDeviceHostId(deps.boxId));
    this.kind = deps.kind;
    this.x = deps.os === "darwin" ? boxDarwinExecutor(() => this.link()) : boxExecutor(() => this.link());
    deps.directGate?.onChange(() => this.emitChange());
  }

  /** An owner's Apple Silicon Mac (not Linux). */
  private get mac(): boolean {
    return this.deps.os === "darwin";
  }

  // -------------------------------------------------------------------------
  // Status
  // -------------------------------------------------------------------------

  state(): DeviceHostState {
    if (!this.deps.settings().android.enabled) return { status: "disabled", detail: `${DEVICE_PLATFORM_LABELS.android} is off in Settings → Devices.` };
    const record = this.deps.record();
    if (!record || record.state === "destroyed" || record.state === "destroying" || record.state === "destroy-failed") return { status: "stopping", detail: "The host is being torn down." };
    if (record.state === "pairing") return { status: "needs-setup", detail: "Pair this machine first (Settings → Ephemeral AI VMs)." };
    if (record.state === "provisioning" && this.phase !== "preparing") return { status: "starting", detail: provisioningDetail(record) };
    if (!this.deps.connection()?.connected) {
      return { status: "unreachable", detail: this.kind === "byo" ? "Your machine is offline (its orq-agent is not connected)." : "Reconnecting to the host…" };
    }
    return this.phaseState();
  }

  async refreshReadiness(signal?: AbortSignal): Promise<DeviceHostReadiness> {
    const link = this.deps.connection();
    if (link?.connected && this.phase !== "preparing" && this.layoutValue) {
      try {
        await this.probeBox(signal);
        await this.refreshStatus();
        if (this.agent && !(await this.agent.check())) await this.agent.ensure(signal).catch(() => undefined);
      } catch (error) {
        this.deps.logger.warn(`[devices] probing ${this.id} failed`, errorText(error));
      }
    }
    return this.readiness();
  }

  capacity(): DeviceCapacity {
    const used = this.leasedCount();
    if (!this.deps.settings().android.enabled || !this.probe) return { used, total: 0 };
    const probedAt = this.sampledAt ?? new Date().toISOString();
    const basis = this.mac ? macAndroidCapacityBasis(this.probe as MacAndroidProbe, this.memAvailable, probedAt) : androidCapacityBasis(this.probe, this.memAvailable, probedAt);
    return { used, total: this.capacityTotal(), basis };
  }

  /** From the probe: CPUs, free memory, and on an own machine its free disk too (rented runners have room to spare); on a Mac what its simulators hold too. */
  protected capacityTotal(): number {
    const running = [...this.emulators.values()].filter((record) => !record.golden).length;
    if (this.mac) {
      const probe = this.probe as MacAndroidProbe | null;
      return macAndroidCapacity({
        cpus: probe?.cpus ?? 1,
        hostBytes: probe?.memTotalBytes ?? null,
        memAvailableBytes: this.memAvailable,
        freeDiskBytes: probe?.diskFreeBytes ?? null,
        running,
        ios: this.deps.siblingLoad?.() ?? NO_LOAD
      });
    }
    return boxAndroidCapacity({
      cpus: this.probe?.cpus ?? 1,
      memAvailableBytes: this.memAvailable,
      running,
      ...(this.kind === "byo" ? { freeDiskBytes: this.probe?.diskFreeBytes ?? null } : {})
    });
  }

  /** An own machine's environment problems, each with its fix: what its probe found, and being asleep or offline. */
  problems(): MachineProblem[] {
    if (this.kind !== "byo") return [];
    const machine = this.machineName();
    if (!this.deps.connection()?.connected && this.deps.record()?.state === "ready") return [unreachableProblem(machine, this.mac ? "macos" : "linux")];
    const gate = this.deps.directGate?.problems() ?? [];
    // A Mac's environment problems (Xcode, developer mode) are its iOS host's; what stops Android there is a readiness check.
    if (this.mac) return [...gate];
    return [...(this.probe ? androidProbeProblems(this.probe, machine) : []), ...gate];
  }

  directStream(): DeviceDirectStream | null {
    return this.hub?.status() === "running" ? (this.deps.directGate?.stream() ?? null) : null;
  }

  /** The machine's own name ("jasper"), for problem messages. */
  private machineName(): string {
    const name = this.deps.record()?.machineName;
    return typeof name === "string" && name ? name : this.mac ? "Your Mac" : "Your Linux machine";
  }

  /** Near its time limit a rented host drains: no new lease is placed on it. */
  pool(): DeviceHostPoolInfo | null {
    return this.draining() ? { draining: true, warm: false, idleSince: null } : null;
  }

  draining(): boolean {
    const deadline = this.deps.record()?.deadlineAt;
    const at = deadline ? Date.parse(deadline) : NaN;
    return Number.isFinite(at) && at - Date.now() < DEADLINE_MARGIN_MS;
  }

  /**
   * Whether the device caches the box workflow restored covered this host (tools, SDK and system
   * image, the first profile's AVD and golden snapshot): `miss` when any had to be built here.
   * Own machines have no cache.
   */
  cacheState(): "hit" | "miss" | "unknown" {
    if (this.kind === "byo" || !this.cache) return "unknown";
    return this.cache.tools && this.cache.sdk && this.cache.golden ? "hit" : "miss";
  }

  // -------------------------------------------------------------------------
  // Preparing
  // -------------------------------------------------------------------------

  protected async prepareSteps(signal: AbortSignal): Promise<void> {
    const basics = this.mac ? "hvf" : "kvm";
    this.step(basics, "Checking the host", "running", 2);
    const probe = await this.probeBox(signal);
    this.requireBasics(probe);
    const layout = this.layout();
    this.step(basics, "Checking the host", "done", 5, this.mac ? macBasicsDetail(probe as MacAndroidProbe) : `Node ${probe.nodeVersion}, KVM ${probe.kvm.access === "sg" ? "through the kvm group" : "available"}, ${probe.cpus} CPUs`);
    await this.x.mkdir(layout.devices, { mode: 0o700 });
    for (const dir of [layout.tmp, layout.home, layout.androidUser, layout.logs, layout.uploads, layout.hubState, layout.downloads, layout.npmCache, layout.agentDeviceState, layout.agentDeviceHome, layout.agentDeviceClaims]) await this.x.mkdir(dir);
    await this.x.mkdir(layout.runtime, { mode: 0o700 });
    await this.reattach();
    const finding: CacheFinding = { tools: true, sdk: true, golden: true };

    if (probe.ffmpeg !== "libx264") await (this.mac ? this.installMacFfmpeg(probe, signal) : this.installFfmpeg(probe, signal));

    if (!this.toolsCurrent()) {
      finding.tools = false;
      await this.installTools(signal);
    } else {
      this.step("tools", "Device tools", "skipped", 20, "Already installed");
    }
    await this.seedScrcpyServer(signal);

    finding.sdk = await this.ensureSdk(probe, signal);
    await this.ensureAvds(probe, signal);

    const first = this.profiles()[0];
    if (first) finding.golden = (await this.prepareGolden(first, signal))?.source === "cache";
    this.cache = finding;
  }

  private requireBasics(probe: AndroidBoxProbe): void {
    const notReady = (message: string) => new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, message);
    if (this.mac) {
      const blocker = macAndroidBlocker(probe as MacAndroidProbe, this.label);
      if (blocker) throw notReady(blocker);
      return;
    }
    if (probe.os !== "Linux") throw notReady(`${this.label} is not a Linux machine: Android emulators need Linux with KVM.`);
    if (this.deps.record()?.kvm === false || probe.kvm.access === "missing" || probe.kvm.access === "denied") {
      const reason = probe.kvm.access === "denied" ? probe.kvm.detail : "it has no usable /dev/kvm (hardware virtualization)";
      throw notReady(`${this.label} cannot run Android emulators: ${reason}`);
    }
    if (probe.nodePath === null || probe.nodeMajor === null || probe.nodeMajor < 22) {
      throw notReady(`${this.label} needs Node.js 22 or newer${probe.nodeVersion ? ` (it has ${probe.nodeVersion})` : ""}: install it there, then try again.`);
    }
  }

  private async probeBox(signal?: AbortSignal): Promise<AndroidBoxProbe> {
    const root = this.mac ? macAndroidRoot(this.link().sys.home) : boxAndroidRoot({ provider: this.deps.record()?.provider ?? "byo", home: this.link().sys.home });
    const result = await this.x.exec("/bin/sh", ["-c", this.mac ? MAC_ANDROID_PROBE_SCRIPT : ANDROID_PROBE_SCRIPT, "probe", root], { timeoutMs: TIMING.probeMs, ...(signal ? { signal } : {}) });
    if (result.exitCode !== 0) throw new Error(`the probe did not run: ${outputTail(result.stderr) || `exit ${result.exitCode}`}`);
    const probe = this.mac ? parseMacAndroidProbe(result.stdout) : parseAndroidProbe(result.stdout);
    const before = this.probe === null ? null : JSON.stringify(this.problems());
    this.probe = probe;
    this.sampledAt = new Date().toISOString();
    if (probe.memAvailableBytes !== null) this.memAvailable = probe.memAvailableBytes;
    if (before !== null && before !== JSON.stringify(this.problems())) this.emitChange();
    if (!this.layoutValue && probe.nodePath) this.layoutValue = androidLayoutAt(root);
    if (this.layoutValue && probe.nodePath) {
      this.buildEnv(probe);
      await this.readToolVersions();
    }
    return probe;
  }

  /** The tools' environment from the probe (the Mac's after installing its JRE again). */
  private buildEnv(probe: AndroidBoxProbe): void {
    const layout = this.layout();
    this.env = buildAndroidEnv(layout, this.mac ? macBaseEnv(probe) : boxBaseEnv(probe), { user: probe.user, nodePath: probe.nodePath!, adbPort: adbServerPort(layout.devices) });
  }

  /** A Mac without ffmpeg with libx264 on its PATH: the pinned build, in the device root's `ffmpeg/bin` (first on the tools' PATH). */
  private async installMacFfmpeg(probe: AndroidBoxProbe, signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    this.working = "ffmpeg";
    this.step("ffmpeg", "Installing ffmpeg", "running", 8);
    this.setDetail("Installing ffmpeg…");
    try {
      await installMacFfmpeg({ executor: this.x, root: layout.devices, downloads: layout.downloads, env: this.env!, signal });
    } catch (error) {
      if (signal.aborted) throw error;
      throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `Installing ffmpeg on ${this.label} failed: ${errorText(error)}`);
    }
    probe.ffmpeg = "libx264";
    (probe as MacAndroidProbe).ffmpegPath = posix.join(layout.devices, "ffmpeg", "bin", "ffmpeg");
    this.step("ffmpeg", "Installing ffmpeg", "done", 12);
  }

  /**
   * Java for the SDK tools: there already, or (a Mac) the pinned JRE installed into the device root
   * now; a Linux machine without it needs the owner (`missing` names the step that needs it).
   */
  private async ensureJava(probe: AndroidBoxProbe, signal: AbortSignal, missing: string): Promise<void> {
    if (probe.java) return;
    if (!this.mac) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, missing);
    const layout = this.layout();
    const previous = this.working;
    this.working = "java";
    this.step("java", "Installing Java", "running", 18);
    this.setDetail("Installing Java for the Android SDK tools…");
    let home: string;
    try {
      home = await installMacJre({ executor: this.x, root: layout.devices, downloads: layout.downloads, env: this.env!, signal });
    } catch (error) {
      if (signal.aborted) throw error;
      throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `Installing Java on ${this.label} failed: ${errorText(error)}`);
    }
    probe.java = true;
    probe.javaHome = home;
    this.buildEnv(probe);
    this.step("java", "Installing Java", "done", 20);
    this.working = previous;
  }

  /** The system image this host's AVDs use (arm64-v8a on a Mac). */
  private systemImage(): string {
    return this.mac ? MAC_ANDROID_SYSTEM_IMAGE : ANDROID_SYSTEM_IMAGE;
  }

  /** A profile as this host runs it (a Mac: its arm64-v8a image). */
  protected override hostProfile(profile: DeviceProfile): DeviceProfile {
    return this.mac ? macProfile(profile) : profile;
  }

  private async installFfmpeg(probe: AndroidBoxProbe, signal: AbortSignal): Promise<void> {
    // Missing ffmpeg is fixable (by the owner without sudo): the host needs setup, it has not failed.
    this.working = "ffmpeg";
    if (!probe.sudo) {
      throw new DeviceError(
        DEVICE_ERROR_CODES.PLATFORM_NOT_READY,
        `${this.label} needs ffmpeg with libx264 to stream emulators: install it there (sudo apt install ffmpeg), then try again.`
      );
    }
    this.step("ffmpeg", "Installing ffmpeg", "running", 8);
    this.setDetail("Installing ffmpeg…");
    const result = await this.x.exec("/bin/sh", ["-c", FFMPEG_INSTALL_SCRIPT], {
      signal,
      timeoutMs: TIMING.installMs,
      onLine: (line) => this.emitProgress({ step: "ffmpeg", label: "Installing ffmpeg", state: "running", logLine: line })
    });
    if (result.exitCode !== 0) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `Installing ffmpeg on ${this.label} failed: ${outputTail(result.stderr || result.stdout) || `exit ${result.exitCode}`}`);
    probe.ffmpeg = "libx264";
    this.step("ffmpeg", "Installing ffmpeg", "done", 12);
  }

  private async installTools(signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    this.working = "tools";
    this.step("tools", "Installing the device tools", "running", 12);
    this.setDetail("Installing the device tools…");
    await writeBoxToolLocks(this.link(), layout.tools);
    const result = await this.x.exec("/bin/sh", ["-c", INSTALL_TOOLS_SCRIPT], {
      env: { ...this.env!, TOOLS: layout.tools },
      signal,
      timeoutMs: TIMING.installMs,
      onLine: (line) => this.emitProgress({ step: "tools", label: "Installing the device tools", state: "running", logLine: line })
    });
    await this.readToolVersions();
    if (result.exitCode !== 0 || !this.toolsCurrent()) {
      throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `Installing the device tools on ${this.label} failed: ${outputTail(result.stderr || result.stdout) || `exit ${result.exitCode}`}`);
    }
    this.step("tools", "Installing the device tools", "done", 20);
  }

  /** The SDK packages and system image; resolves whether everything was there already (the cache). */
  private async ensureSdk(probe: AndroidBoxProbe, signal: AbortSignal): Promise<boolean> {
    const layout = this.layout();
    const image = this.systemImage();
    const ids = ["cmdline-tools", ...SDK_PACKAGES, image];
    const missing: string[] = [];
    for (const id of ids) if (!(await packageInstalledOn(this.x, layout.sdk, id))) missing.push(id);
    if (missing.length === 0) {
      this.step("android-sdk", "Android SDK", "skipped", 50, "Already installed");
      return true;
    }
    await this.ensureJava(probe, signal, `${this.label} needs Java 17 or newer for the Android SDK tools: install it there (sudo apt install openjdk-17-jre-headless), then try again.`);
    if (missing.includes("cmdline-tools") && !probe.unzip) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} needs unzip for the Android SDK: install it there${this.mac ? "" : " (sudo apt install unzip)"}, then try again.`);
    this.working = "android-sdk";
    const label = "Installing the Android SDK and system image";
    this.setDetail(`${label}…`);
    const report = (percent: number | null, line: string) =>
      this.emitProgress({ step: "android-sdk", label, state: "running", logLine: line, ...(percent !== null ? { detail: `${percent} %` } : {}), percent: 20 + Math.round(((percent ?? 0) / 100) * 30) });
    this.step("android-sdk", label, "running", 20);
    const deps: SdkDeps = { exec: this.x.exec, download: this.x.download, env: this.env!, downloads: layout.downloads, executor: this.x, ...(this.mac ? { platform: "darwin-arm64" as const } : {}) };
    const sdkSignal = AbortSignal.any([signal, AbortSignal.timeout(TIMING.sdkMs)]);
    await installCmdlineTools({ sdk: layout.sdk, avd: layout.avd }, deps, sdkSignal, report);
    await acceptLicenses({ sdk: layout.sdk, avd: layout.avd }, deps, sdkSignal);
    await installSdkPackages({ sdk: layout.sdk, avd: layout.avd }, [...SDK_PACKAGES, image], deps, sdkSignal, report);
    this.step("android-sdk", label, "done", 50);
    return false;
  }

  /** An AVD for every configured profile (the cache's are kept; outdated ones of ours are made again while none of their instances runs). */
  private async ensureAvds(probe: AndroidBoxProbe, signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    for (const profile of this.profiles()) {
      const state = await boxAvdState(this.x, layout.avd, profile);
      if (state === "cache" || state === "built" || (state === "outdated" && this.instancesOf(profile.id) > 0)) continue;
      await this.ensureJava(probe, signal, `${this.label} needs Java 17 or newer to create emulators: install it there, then try again.`);
      this.working = "avds";
      this.step("avds", `Creating the ${profile.label} emulator`, "running", 52);
      await this.queue.run(profile.id, () => createAvd({ sdk: layout.sdk, avd: layout.avd }, profile, { exec: this.x.exec, env: this.env!, executor: this.x }, signal));
      this.step("avds", `Creating the ${profile.label} emulator`, "done", 58);
    }
  }

  /**
   * The profile's usable golden snapshot, made here when missing (its AVD made first). Null when it
   * cannot be made now (instances of an older AVD run): the lease then boots cold.
   */
  protected ensureGolden(profile: DeviceProfile, signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<BoxGolden | null> {
    return this.queue.run(profile.id, async () => {
      const layout = this.layout();
      let state: BoxAvdState = await boxAvdState(this.x, layout.avd, profile);
      if (state === "missing" || state === "outdated") {
        if (this.instancesOf(profile.id) > 0) return null;
        onProgress({ step: "prepare-device", label: `Creating the ${profile.label} emulator`, state: "running" });
        await createAvd({ sdk: layout.sdk, avd: layout.avd }, profile, { exec: this.x.exec, env: this.env!, executor: this.x }, signal);
        state = "built";
      }
      const revision = await this.emulatorRevision();
      const found = await boxGolden(this.x, layout.avd, profile, state, revision);
      if (found) return found;
      // A snapshot is taken from a writable boot: never while read-only instances of the AVD run.
      if (this.instancesOf(profile.id) > 0) return null;
      const modes = this.gpuModes(revision);
      const hostGpu = this.probe ? usableHostGpu(this.probe.gpu) : null;
      const failures: string[] = [];
      let hostFailed = false;
      for (const gpu of modes) {
        await clearGolden(layout.avd, profile.id, this.x);
        try {
          const checkRender = gpu === HOST_GPU_MODE ? (serial: string, renderSignal: AbortSignal) => this.checkHardwareRender(serial, renderSignal) : undefined;
          await this.makeGolden(profile, gpu, checkRender, signal, onProgress);
          if (gpu === HOST_GPU_MODE) await this.rememberHostGpu(null);
          // `host` failed where a software mode works: later goldens skip it on this GPU and emulator. When no mode
          // works, the machine has another problem (a full disk, a lost link).
          else if (hostFailed && hostGpu) await this.rememberHostGpu(gpuSignature(hostGpu, revision));
          const golden = await this.writeGoldenMarker(profile, gpu, revision);
          this.deps.logger.info(`[devices] golden ${profile.id} on ${this.id}: made with -gpu ${gpu}`);
          return golden;
        } catch (error) {
          if (signal.aborted) throw error;
          if (gpu === HOST_GPU_MODE) hostFailed = true;
          failures.push(`${gpu}: ${errorText(error)}`);
          this.deps.logger.warn(`[devices] golden ${profile.id} on ${this.id} with -gpu ${gpu} failed: ${errorText(error)}`);
        }
      }
      throw new Error(failures.join("; "));
    });
  }

  /** The GPU modes a golden made here tries now, best first ({@link boxGpuModes}). */
  private gpuModes(emulatorRevision: string | null): string[] {
    const failed = this.stateExtra.gpuHostFailed;
    return boxGpuModes(this.kind, this.probe ? usableHostGpu(this.probe.gpu) : null, typeof failed === "string" ? failed : null, emulatorRevision);
  }

  /** A `host` golden boot must render on the GPU ({@link hostRenderProblem}): the emulator silently falls back to SwiftShader for a GPU it blocklists. */
  private async checkHardwareRender(serial: string, signal: AbortSignal): Promise<void> {
    const adb = adbPath(this.layout().sdk);
    const dump = await this.x.exec(adb, ["-s", serial, "shell", "dumpsys SurfaceFlinger"], { env: this.env!, signal, timeoutMs: 30_000 });
    const frame = await this.x.exec(adb, ["-s", serial, "shell", FRAME_BYTES_SCRIPT], { env: this.env!, signal, timeoutMs: 30_000 });
    const problem = hostRenderProblem(dump.exitCode === 0 ? dump.stdout : "", frame.exitCode === 0 ? frame.stdout : "");
    if (problem) throw new Error(problem);
  }

  /** The software GPU mode a `host` lease falls back to. */
  private softwareGpuMode(): string {
    return boxGpuModes(this.kind, null, null, null)[0]!;
  }

  /** Remember (or, with null, forget) the GPU and emulator `-gpu host` failed on, in the box's state file. */
  private async rememberHostGpu(signature: string | null): Promise<void> {
    if ((this.stateExtra.gpuHostFailed ?? null) === signature) return;
    if (signature === null) delete this.stateExtra.gpuHostFailed;
    else this.stateExtra.gpuHostFailed = signature;
    await this.persistState();
  }

  // -------------------------------------------------------------------------
  // Devices
  // -------------------------------------------------------------------------

  protected async launchLease(profile: DeviceProfile, golden: BoxGolden | null, leaseId: string, signal: AbortSignal, progress: LaunchProgress): Promise<EmulatorRecord> {
    // A `host` snapshot renders through the X display it was made with: none now (logged out), boot cold in software.
    if (golden?.gpu === HOST_GPU_MODE && !(this.probe && usableHostGpu(this.probe.gpu))) golden = null;
    const gpu = golden?.gpu ?? this.gpuModes(await this.emulatorRevision())[0]!;
    try {
      return await this.launch(profile, leaseId, golden ? { gpu, snapshot: golden.snapshot } : { gpu, coldBoot: true }, signal, progress);
    } catch (error) {
      if (signal.aborted || isDeviceError(error) || (!golden && gpu !== HOST_GPU_MODE)) throw error;
      // The snapshot did not load (another emulator build, a broken restore), or the GPU renderer
      // did not start (the display went away): boot it cold, in software instead of on the GPU.
      const retry = gpu === HOST_GPU_MODE ? this.softwareGpuMode() : gpu;
      this.deps.logger.warn(`[devices] ${profile.id} on ${this.id} did not boot${golden ? ` from ${golden.snapshot}` : ""} with -gpu ${gpu} (${errorText(error)}); booting it cold with -gpu ${retry}`);
      progress("start-device", `Starting ${profile.label} (cold boot)`);
      return await this.launch(profile, leaseId, { gpu: retry, coldBoot: true }, signal, progress);
    }
  }

  async destroy(): Promise<void> {
    if (!this.deps.destroyBox) throw new DeviceError("INVALID_ARGUMENT", `${this.label} is your own machine: it is never destroyed.`);
    await this.deps.destroyBox();
  }

  // -------------------------------------------------------------------------
  // Internals
  // -------------------------------------------------------------------------

  protected nodePath(): string {
    return this.probe!.nodePath!;
  }

  /** The viewer's direct routes (best effort: without them it streams through the daemon). */
  protected override hubStarted(): void {
    const layout = this.layout();
    void this.deps.directGate?.ensure({ nodePath: this.nodePath(), root: layout.devices, hubStateDir: layout.hubState, env: gateEnv(boxBaseEnv(this.probe!)) });
  }

  protected kvmMode(): KvmMode {
    return this.probe?.kvm.access === "sg" ? "sg" : "direct";
  }

  protected launchEnv(gpu: string | undefined): NodeJS.ProcessEnv {
    const hostGpu = gpu === HOST_GPU_MODE && this.probe ? usableHostGpu(this.probe.gpu) : null;
    return hostGpu ? { ...this.env!, ...hostGpu.env } : this.env!;
  }

  protected logFiles(logPath: string): string[] {
    return [logPath];
  }

  protected async emulatorLog(logPath: string): Promise<string> {
    return (await this.x.readText(logPath)) ?? "";
  }

  /** The SDK / AVD / tool part of readiness, from the box. */
  protected override async refreshStatus(): Promise<void> {
    const probe = this.probe;
    if (!probe || !this.layoutValue) return;
    const layout = this.layoutValue;
    const installed = (id: string) => packageInstalledOn(this.x, layout.sdk, id);
    const revision = await this.emulatorRevision();
    const avds = [];
    for (const profile of this.profiles()) {
      const state = await boxAvdState(this.x, layout.avd, profile);
      const golden = state === "missing" ? null : await boxGolden(this.x, layout.avd, profile, state, revision);
      avds.push({ profile: profile.id, label: profile.label, created: state === "cache" || state === "built", snapshot: golden !== null, ...(state === "outdated" ? { outdated: true } : {}) });
    }
    this.readinessProbe = {
      kvm: probe.kvm,
      nodeVersion: probe.nodeVersion ?? "none",
      ffmpeg: probe.ffmpeg,
      java: probe.java,
      packages: { cmdlineTools: await installed("cmdline-tools"), platformTools: await installed("platform-tools"), emulator: await installed("emulator"), systemImage: await installed(this.systemImage()) },
      avds,
      tools: (["expo-device-hub", "agent-device"] as const).map((name) => ({
        name,
        version: DEVICE_TOOL_VERSIONS[name],
        installed: (name === "agent-device" ? this.toolVersions?.agent : this.toolVersions?.hub) === DEVICE_TOOL_VERSIONS[name]
      })),
      ...(this.mac ? { systemImage: this.systemImage() } : {})
    };
    this.emitChange();
  }

  protected checks(): DeviceReadinessCheck[] {
    const evaluated = this.readinessProbe ? evaluateReadiness(this.readinessProbe) : null;
    const base: DeviceReadinessCheck[] = evaluated
      ? (this.mac && this.probe ? macAndroidChecks(evaluated, this.probe as MacAndroidProbe) : evaluated).map((check) => ({ ...check, ...(check.fixActionId ? { fixActionId: FIX_ACTIONS.sdk } : {}) }))
      : this.mac
        ? macUncheckedChecks()
        : [
            { id: "kvm", label: "Hardware virtualization (/dev/kvm)", state: "missing", detail: "Not checked yet" },
            { id: "node", label: "Node.js 22 or newer", state: "missing", detail: "Not checked yet" }
          ];
    return markWorking([...base, ...this.helperChecks()], this.working);
  }
}

/** The stream gate's environment: the probed PATH (and locale), defined values only. */
function gateEnv(env: NodeJS.ProcessEnv): Record<string, string> {
  return Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] => typeof entry[1] === "string"));
}
