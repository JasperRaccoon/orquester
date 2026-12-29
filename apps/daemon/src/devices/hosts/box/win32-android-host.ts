/**
 * An owner's Windows machine running Android emulators: a
 * paired `windows` machine (its orq-agent reports `win32`) with Device simulators on. The shared
 * Android modules (`../../android/*`, `createAvd`) run there through the Windows executor
 * (`win32-executor.ts`); what is Windows-specific is in `win32-remote.ts`.
 *
 * Preparing ({@link BoxWindowsAndroidHost.prepare}; idempotent, reuses what runs):
 * 1. the PowerShell probe: the device root in the signed-in user's profile, WHPX (the feature on
 *    and the hypervisor running — else the host needs the owner, with the exact fix), memory, CPUs,
 *    disk, GPUs; reattach to what `android-host.json` records;
 * 2. the pinned archives (Node, the Temurin JRE, platform-tools, the emulator with its
 *    `package.xml`, cmdline-tools, the x86_64 `google_apis` image), each checked by SHA-256 there;
 *    then `emulator -accel-check` must report WHPX usable;
 * 3. the pinned npm tools (the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node),
 *    the scrcpy-server jar;
 * 4. the profiles' AVDs (1536 MB guest RAM) and the first profile's golden snapshot `orq-golden`,
 *    trying `-gpu host` in the desktop session (only with orq-agent's desktop-session helper),
 *    `-gpu angle_indirect` from the service session, then `swiftshader_indirect`; a hardware mode
 *    that fails while a later one works is remembered in `android-host.json` (`windowsGpuFailed`)
 *    for that GPU, driver and emulator;
 * 5. adb's server, the hub (`hub-launcher.mjs` uploaded, `--require-token`, its token read from its
 *    state file there) and the agent-device daemon, both forwarded here; agent-device on this machine.
 *
 * Leases boot read-only from `orq-golden` with its GPU mode — cold, with the best service-session
 * mode, when that mode needs a desktop session the box has none of now. Video goes through the
 * daemon's hub proxy (the direct stream gate does not run on Windows yet).
 */

import { posix } from "node:path";

import {
  boxDeviceHostId,
  DEVICE_ERROR_CODES,
  DEVICE_PLATFORM_LABELS,
  type DeviceCapacity,
  type DeviceHostReadiness,
  type DeviceProfile,
  type DeviceReadinessCheck,
  type MachineProblem
} from "@orquester/api";

import { DEVICE_TOOL_VERSIONS } from "../../../boxes/github/device-cache.ts";
import { type KvmMode, readEmulatorLog } from "../../android/emulator.ts";
import { adbServerPort, androidLayoutAt } from "../../android/env.ts";
import { lastLine } from "../../android/exec.ts";
import type { DeviceExecutor } from "../../android/executor.ts";
import { FIX_ACTIONS } from "../../android/readiness.ts";
import type { EmulatorRecord } from "../../android/state.ts";
import { DeviceError, errorText, isDeviceError } from "../../errors.ts";
import type { DeviceHostProgress, DeviceHostState } from "../../host.ts";
import { adbPath, avdDir, clearGolden, createAvd } from "../../toolchain/android-sdk.ts";
import { NATIVE_PREBUILDS, NPM_CI_ARGS } from "../../toolchain/npm-tools.ts";
import { BoxAndroidHostBase, type BoxAndroidHostBaseDeps, type LaunchProgress, markWorking } from "./android-host-base.ts";
import { type BoxGolden, boxAvdState, boxGolden } from "./android-remote.ts";
import { unreachableProblem } from "./problems.ts";
import { outputTail, writeBoxToolLocks } from "./remote.ts";
import { runPowerShell, windowsBoxExecutor } from "./win32-executor.ts";
import {
  buildWindowsAndroidEnv,
  hasWindowsAvdRam,
  parseWindowsProbe,
  patchWindowsAvdConfig,
  readGpuFailures,
  NoDesktopSessionError,
  tryGpuModes,
  whpxProblem,
  whpxReady,
  WIN_CONSOLE_USER_SCRIPT,
  WIN_INSTALL_ARCHIVE_SCRIPT,
  WIN_PROBE_SCRIPT,
  WINDOWS_ANDROID_ARTIFACTS,
  WINDOWS_EMULATOR_BYTES,
  WINDOWS_EMULATOR_PACKAGE_XML,
  WINDOWS_HOST_GPU_MODE,
  WINDOWS_TOOLCHAIN_DISK_BYTES,
  windowsAndroidCapacity,
  windowsArtifactZip,
  windowsCapacityBasis,
  windowsGpuPlan,
  windowsGpuSignature,
  windowsHostGpu,
  windowsLeaseLaunch,
  windowsNodePath,
  windowsNpmCli,
  windowsProbeProblems,
  windowsRendersInSoftware,
  type WindowsAndroidProbe,
  type WindowsArtifact,
  type WindowsGpuAttempt,
  type WindowsGpuFailures
} from "./win32-remote.ts";

const TIMING = {
  probeMs: 3 * 60_000,
  /** One archive: download (the system image is 1.7 GB), check, unpack. */
  artifactMs: 60 * 60_000,
  installMs: 20 * 60_000,
  bootMs: 6 * 60_000,
  goldenBootMs: 6 * 60_000,
  startServerMs: 60_000,
  sampleMs: 30_000,
  pidPollMs: 500,
  killServerMs: 20_000
};

/** The state file's key for the hardware GPU modes that failed (`WindowsGpuFailures`). */
const GPU_FAILED_KEY = "windowsGpuFailed";

export class BoxWindowsAndroidHost extends BoxAndroidHostBase<BoxAndroidHostBaseDeps> {
  readonly kind = "byo" as const;

  protected readonly x: DeviceExecutor;
  protected readonly timing = TIMING;
  protected readonly place = "machine";
  protected readonly emulatorBytes = WINDOWS_EMULATOR_BYTES;
  private probe: WindowsAndroidProbe | null = null;
  /** What of the pinned toolchain is in place (artifact id → installed). */
  private installed = new Map<WindowsArtifact["id"], boolean>();
  /** The GPU mode the first profile's golden snapshot was made with (null: none yet). */
  private goldenGpu: string | null = null;

  constructor(deps: BoxAndroidHostBaseDeps) {
    super(deps, boxDeviceHostId(deps.boxId));
    this.x = windowsBoxExecutor(() => this.link(), { root: () => this.layoutValue?.devices ?? null });
  }

  // -------------------------------------------------------------------------
  // Status
  // -------------------------------------------------------------------------

  state(): DeviceHostState {
    if (!this.deps.settings().android.enabled) return { status: "disabled", detail: `${DEVICE_PLATFORM_LABELS.android} is off in Settings → Devices.` };
    const record = this.deps.record();
    if (!record || record.state === "destroyed" || record.state === "destroying" || record.state === "destroy-failed") return { status: "stopping", detail: "The machine is being removed." };
    if (record.state === "pairing") return { status: "needs-setup", detail: "Pair this machine first (Settings → Machines)." };
    if (!this.deps.connection()?.connected) return { status: "unreachable", detail: "Your Windows machine is offline (its orq-agent is not connected)." };
    return this.phaseState();
  }

  async refreshReadiness(signal?: AbortSignal): Promise<DeviceHostReadiness> {
    if (this.deps.connection()?.connected && this.phase !== "preparing") {
      try {
        await this.probeBox(signal);
        if (this.layoutValue) await this.refreshInstalled();
        if (this.agent && !(await this.agent.check())) await this.agent.ensure(signal).catch(() => undefined);
      } catch (error) {
        this.deps.logger.warn(`[devices] probing ${this.id} failed`, errorText(error));
      }
      this.checkedAt = new Date().toISOString();
      this.emitChange();
    }
    return this.readiness();
  }

  capacity(): DeviceCapacity {
    const used = this.leasedCount();
    if (!this.deps.settings().android.enabled || !this.probe) return { used, total: 0 };
    return { used, total: this.capacityTotal(), basis: windowsCapacityBasis(this.probe, this.memAvailable, this.sampledAt ?? new Date().toISOString()) };
  }

  protected capacityTotal(): number {
    if (!this.probe || !whpxReady(this.probe)) return 0;
    const running = [...this.emulators.values()].filter((record) => !record.golden).length;
    return windowsAndroidCapacity({ cpus: this.probe.cpus, freeMemBytes: this.memAvailable ?? this.probe.freeMemBytes, running, freeDiskBytes: this.probe.diskFreeBytes });
  }

  problems(): MachineProblem[] {
    const machine = this.machineName();
    if (!this.deps.connection()?.connected && this.deps.record()?.state === "ready") return [unreachableProblem(machine, "linux")];
    return this.probe ? windowsProbeProblems(this.probe, { machine, desktopSession: this.desktopSession(), goldenGpu: this.goldenGpu }) : [];
  }

  pool(): null {
    return null;
  }

  // -------------------------------------------------------------------------
  // Preparing
  // -------------------------------------------------------------------------

  protected async prepareSteps(signal: AbortSignal): Promise<void> {
    this.working = "whpx";
    this.step("whpx", "Checking the machine", "running", 2);
    let probe = await this.probeBox(signal);
    this.requireBasics(probe);
    const layout = this.layout();
    this.step("whpx", "Checking the machine", "done", 5, `WHPX on, ${probe.cpus} CPUs, ${gib(probe.freeMemBytes)} free`);
    for (const dir of [layout.devices, layout.tmp, layout.home, layout.androidUser, layout.logs, layout.uploads, layout.hubState, layout.downloads, layout.npmCache, layout.agentDeviceState, layout.agentDeviceHome, layout.agentDeviceClaims, layout.runtime]) await this.x.mkdir(dir);
    await this.reattach();

    await this.refreshInstalled();
    const missing = WINDOWS_ANDROID_ARTIFACTS.filter((artifact) => !this.installed.get(artifact.id));
    if (missing.length > 0 && probe.diskFreeBytes !== null && probe.diskFreeBytes < WINDOWS_TOOLCHAIN_DISK_BYTES) {
      this.working = "disk";
      throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${this.label} needs about ${gib(WINDOWS_TOOLCHAIN_DISK_BYTES)} free on its system drive for the Android tools (it has ${gib(probe.diskFreeBytes)}): free some space there, then try again.`);
    }
    for (const [index, artifact] of missing.entries()) await this.installArtifact(artifact, signal, 6 + Math.round((index / missing.length) * 40));
    if (missing.some((artifact) => artifact.id === "emulator")) {
      // The emulator's own WHPX check, now that it is there.
      probe = await this.probeBox(signal);
      this.requireBasics(probe);
    }

    if (!this.toolsCurrent()) await this.installTools(signal);
    else this.step("tools", "Device tools", "skipped", 50, "Already installed");
    await this.seedScrcpyServer(signal);

    await this.ensureAvds(signal);
    const first = this.profiles()[0];
    if (first) await this.prepareGolden(first, signal);
  }

  /** What the owner must fix before anything is installed: a user profile for the device root, and WHPX. */
  private requireBasics(probe: WindowsAndroidProbe): void {
    const notReady = (message: string) => new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, message);
    if (!probe.root) throw notReady(`${this.label} has no user profile to keep the Android tools in: sign in to it once with the account that will use it, then try again.`);
    const whpx = whpxProblem(probe, this.machineName());
    if (whpx) throw notReady(`${whpx.message} ${whpx.fix ?? ""}`.trim());
  }

  private async probeBox(signal?: AbortSignal): Promise<WindowsAndroidProbe> {
    const value = await runPowerShell(() => this.link(), WIN_PROBE_SCRIPT, { timeoutMs: TIMING.probeMs, ...(signal ? { signal } : {}) });
    const probe = parseWindowsProbe(JSON.stringify(value));
    const before = this.probe === null ? null : JSON.stringify(this.problems());
    this.probe = probe;
    this.sampledAt = new Date().toISOString();
    if (probe.freeMemBytes !== null) this.memAvailable = probe.freeMemBytes;
    if (!this.layoutValue && probe.root) this.layoutValue = androidLayoutAt(probe.root);
    if (this.layoutValue) {
      this.env = buildWindowsAndroidEnv(this.layoutValue, probe, { root: this.layoutValue.devices, adbPort: adbServerPort(this.layoutValue.devices) });
      await this.readToolVersions();
    }
    if (before !== null && before !== JSON.stringify(this.problems())) this.emitChange();
    return probe;
  }

  /** With nobody signed in at the last probe, look again: automatic sign-in may finish after orq-agent connects. */
  protected override async sample(): Promise<void> {
    await super.sample();
    if (!this.probe || this.probe.consoleUser) return;
    const value = await runPowerShell(() => this.link(), WIN_CONSOLE_USER_SCRIPT).catch(() => null);
    if (typeof value?.consoleUser !== "string" || !value.consoleUser) return;
    this.probe = { ...this.probe, consoleUser: value.consoleUser };
    this.emitChange();
  }

  /** Which pinned archives are in place (their pin file and marker file). */
  private async refreshInstalled(): Promise<void> {
    const root = this.layout().devices;
    for (const artifact of WINDOWS_ANDROID_ARTIFACTS) {
      const dest = posix.join(root, artifact.dest);
      const pin = ((await this.x.readText(posix.join(dest, ".orq-pin"))) ?? "").trim().toLowerCase();
      let ok = pin === artifact.sha256 && (await this.x.exists(posix.join(dest, artifact.check)));
      if (ok && artifact.id === "emulator") ok = await this.x.exists(posix.join(dest, "package.xml"));
      this.installed.set(artifact.id, ok);
    }
  }

  private async installArtifact(artifact: WindowsArtifact, signal: AbortSignal, percent: number): Promise<void> {
    const layout = this.layout();
    const step = `win:${artifact.id}`;
    const label = `Installing ${artifact.label} ${artifact.version}`;
    this.working = step;
    this.step(step, label, "running", percent, artifact.size ? `${Math.round(artifact.size / 1e6)} MB` : undefined);
    this.setDetail(`${label}…`);
    const dest = posix.join(layout.devices, artifact.dest);
    const value = await runPowerShell(() => this.link(), WIN_INSTALL_ARCHIVE_SCRIPT, {
      env: { ORQ_URL: artifact.url, ORQ_SHA256: artifact.sha256, ORQ_ZIP: windowsArtifactZip(layout, artifact), ORQ_DEST: dest, ORQ_INNER: artifact.inner, ORQ_CHECK: artifact.check.replace(/\//g, "\\") },
      timeoutMs: TIMING.artifactMs,
      signal
    });
    if (value.ok !== true) throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${label} on ${this.label} failed: ${typeof value.error === "string" ? value.error : "no reason given"}`);
    if (artifact.id === "emulator") await this.x.writeText(posix.join(dest, "package.xml"), WINDOWS_EMULATOR_PACKAGE_XML);
    this.installed.set(artifact.id, true);
    this.step(step, label, "done", percent, value.cached === true ? "Already there" : undefined);
  }

  /** The pinned npm tools: the shipped lockfile, `npm ci --ignore-scripts` with the pinned Node, then the native prebuilds. */
  private async installTools(signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    const root = layout.devices;
    this.working = "tools";
    const label = "Installing the device tools";
    this.step("tools", label, "running", 48);
    this.setDetail(`${label}…`);
    await writeBoxToolLocks(this.link(), layout.tools);
    const node = windowsNodePath(root);
    const onLine = (line: string) => this.emitProgress({ step: "tools", label, state: "running", logLine: line });
    const result = await this.x.exec(node, [windowsNpmCli(root), ...NPM_CI_ARGS], { env: this.env!, cwd: layout.tools, signal, timeoutMs: TIMING.installMs, onLine });
    if (result.exitCode === 0) {
      for (const [pkg, step] of Object.entries(NATIVE_PREBUILDS)) {
        const dir = posix.join(layout.tools, pkg);
        if (!(await this.x.exists(dir))) continue;
        const built = await this.x.exec(node, [posix.join(layout.tools, step.script), ...step.args], { env: this.env!, cwd: dir, signal, timeoutMs: TIMING.installMs, onLine });
        if (built.exitCode !== 0) onLine(`warning: the prebuilt binary of ${pkg.replace("node_modules/", "")} was not installed (${lastLine(built) || `exit ${built.exitCode}`}); the hub fetches it when WebRTC is first used.`);
      }
    }
    await this.readToolVersions();
    if (result.exitCode !== 0 || !this.toolsCurrent()) {
      throw new DeviceError(DEVICE_ERROR_CODES.PLATFORM_NOT_READY, `${label} on ${this.label} failed: ${outputTail(result.stderr || result.stdout) || `exit ${result.exitCode}`}`);
    }
    this.step("tools", label, "done", 50);
  }

  /** An AVD for every configured profile, with the Windows guest RAM (outdated ones made again while none of their instances runs). */
  private async ensureAvds(signal: AbortSignal): Promise<void> {
    for (const profile of this.profiles()) {
      const state = await this.avdUsable(profile);
      if (state === "usable" || (state === "outdated" && this.instancesOf(profile.id) > 0)) continue;
      this.working = "avds";
      this.step("avds", `Creating the ${profile.label} emulator`, "running", 52);
      await this.queue.run(profile.id, () => this.createAvd(profile, signal));
      this.step("avds", `Creating the ${profile.label} emulator`, "done", 58);
    }
  }

  /** The AVD is current (its marker names this config) and has the Windows guest RAM. */
  private async avdUsable(profile: DeviceProfile): Promise<"usable" | "outdated" | "missing"> {
    const layout = this.layout();
    const state = await boxAvdState(this.x, layout.avd, profile);
    if (state === "missing") return "missing";
    if (state === "outdated") return "outdated";
    const config = (await this.x.readText(posix.join(avdDir(layout.avd, profile.id), "config.ini"))) ?? "";
    return hasWindowsAvdRam(config) ? "usable" : "outdated";
  }

  private async createAvd(profile: DeviceProfile, signal: AbortSignal): Promise<void> {
    const layout = this.layout();
    await createAvd({ sdk: layout.sdk, avd: layout.avd }, profile, { exec: this.x.exec, env: this.env!, executor: this.x }, signal);
    const configPath = posix.join(avdDir(layout.avd, profile.id), "config.ini");
    await this.x.writeText(configPath, patchWindowsAvdConfig((await this.x.readText(configPath)) ?? ""));
  }

  private desktopSession(): boolean {
    return this.deps.connection()?.capabilities?.includes("desktop-session") === true;
  }

  /** The modes a golden made now tries, best first. */
  private async gpuPlan(): Promise<WindowsGpuAttempt[]> {
    return windowsGpuPlan({ desktopSession: this.desktopSession(), gpu: this.probe ? windowsHostGpu(this.probe.gpus) : null, failed: readGpuFailures(this.stateExtra[GPU_FAILED_KEY]), emulatorRevision: await this.emulatorRevision() });
  }

  /** The profile's usable golden snapshot, made here when missing; null when it cannot be made now (instances of an older AVD run). */
  protected ensureGolden(profile: DeviceProfile, signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<BoxGolden | null> {
    return this.queue.run(profile.id, async () => {
      const layout = this.layout();
      const usable = await this.avdUsable(profile);
      if (usable !== "usable") {
        if (this.instancesOf(profile.id) > 0) return null;
        onProgress({ step: "prepare-device", label: `Creating the ${profile.label} emulator`, state: "running" });
        await this.createAvd(profile, signal);
      }
      const revision = await this.emulatorRevision();
      const found = await boxGolden(this.x, layout.avd, profile, await boxAvdState(this.x, layout.avd, profile), revision);
      if (found) {
        if (profile.id === this.profiles()[0]?.id) this.goldenGpu = found.gpu;
        return found;
      }
      if (this.instancesOf(profile.id) > 0) return null;
      const gpu = this.probe ? windowsHostGpu(this.probe.gpus) : null;
      const worked = await tryGpuModes(
        await this.gpuPlan(),
        async (attempt) => {
          await clearGolden(layout.avd, profile.id, this.x);
          const checkRender = attempt.hardware ? (serial: string, renderSignal: AbortSignal) => this.checkHardwareRender(serial, renderSignal, attempt.gpu) : undefined;
          await this.makeGolden(profile, attempt.gpu, checkRender, signal, onProgress);
        },
        async (attempt, failed) => {
          if (attempt.gpu === "swiftshader_indirect") return;
          await this.rememberGpu(attempt.gpu, failed && gpu ? windowsGpuSignature(gpu, revision) : null);
          if (failed) this.deps.logger.warn(`[devices] golden ${profile.id} on ${this.id}: -gpu ${attempt.gpu} (${attempt.session} session) failed; it is skipped for this GPU and emulator`);
        },
        signal
      );
      const golden = await this.writeGoldenMarker(profile, worked.gpu, revision);
      if (profile.id === this.profiles()[0]?.id) this.goldenGpu = worked.gpu;
      this.deps.logger.info(`[devices] golden ${profile.id} on ${this.id}: made with -gpu ${worked.gpu} (${worked.session} session)`);
      this.emitChange();
      return golden;
    });
  }

  /** A hardware mode must render on the GPU: the emulator falls back to a software rasterizer (SwiftShader, Microsoft's WARP) silently. */
  private async checkHardwareRender(serial: string, signal: AbortSignal, gpu: string): Promise<void> {
    const dump = await this.x.exec(adbPath(this.layout().sdk), ["-s", serial, "shell", "dumpsys SurfaceFlinger"], { env: this.env!, signal, timeoutMs: 30_000 });
    const logPath = this.emulators.get(serial)?.logPath;
    const log = logPath ? await this.emulatorLog(logPath) : "";
    if (windowsRendersInSoftware(dump.exitCode === 0 ? dump.stdout : "", log) === true) throw new Error(`-gpu ${gpu} rendered in software (the emulator did not reach this GPU)`);
  }

  /** Remember (with a signature) or forget (null) a hardware mode's failure, in the machine's state file. */
  private async rememberGpu(mode: string, signature: string | null): Promise<void> {
    const failures: WindowsGpuFailures = readGpuFailures(this.stateExtra[GPU_FAILED_KEY]);
    const key = mode as keyof WindowsGpuFailures;
    if ((failures[key] ?? null) === signature) return;
    if (signature === null) delete failures[key];
    else failures[key] = signature;
    if (Object.keys(failures).length === 0) delete this.stateExtra[GPU_FAILED_KEY];
    else this.stateExtra[GPU_FAILED_KEY] = failures;
    await this.persistState();
  }

  // -------------------------------------------------------------------------
  // Devices
  // -------------------------------------------------------------------------

  protected async launchLease(profile: DeviceProfile, golden: BoxGolden | null, leaseId: string, signal: AbortSignal, progress: LaunchProgress): Promise<EmulatorRecord> {
    const plan = await this.gpuPlan();
    const launch = windowsLeaseLaunch(golden, plan, this.desktopSession());
    try {
      return await this.launch(profile, leaseId, launch, signal, progress);
    } catch (error) {
      const noDesktop = error instanceof NoDesktopSessionError;
      if (signal.aborted || (!launch.snapshot && !noDesktop) || isDeviceError(error)) throw error;
      // The snapshot did not load (another emulator build, a broken restore): boot it cold. Nobody signed in at the
      // desktop: in a mode that does without it.
      this.deps.logger.warn(`[devices] ${profile.id} on ${this.id} did not boot from ${launch.snapshot ?? "a cold start"} (${errorText(error)}); booting it cold`);
      progress("start-device", `Starting ${profile.label} (cold boot)`);
      return await this.launch(profile, leaseId, noDesktop ? windowsLeaseLaunch(golden, plan, false) : { gpu: launch.gpu, coldBoot: true }, signal, progress);
    }
  }

  async destroy(): Promise<void> {
    throw new DeviceError("INVALID_ARGUMENT", `${this.label} is your own machine: it is never destroyed.`);
  }

  // -------------------------------------------------------------------------
  // Internals
  // -------------------------------------------------------------------------

  private machineName(): string {
    const name = this.deps.record()?.machineName;
    return typeof name === "string" && name ? name : "Your Windows machine";
  }

  protected override capacityLimit(total: number): string {
    return `${total} emulator${total === 1 ? "" : "s"} now (its free memory decides)`;
  }

  protected nodePath(): string {
    return windowsNodePath(this.layout().devices);
  }

  protected kvmMode(): KvmMode {
    return "direct";
  }

  protected launchEnv(): NodeJS.ProcessEnv {
    return this.env!;
  }

  /** Start-Process keeps stdout and stderr apart. */
  protected logFiles(logPath: string): string[] {
    return [logPath, `${logPath}.err`];
  }

  protected emulatorLog(logPath: string): Promise<string> {
    return readEmulatorLog(this.x, logPath);
  }

  protected checks(): DeviceReadinessCheck[] {
    const probe = this.probe;
    const checks: DeviceReadinessCheck[] = [];
    const whpx = probe ? whpxProblem(probe, this.machineName()) : null;
    checks.push(
      !probe
        ? { id: "whpx", label: "Windows Hypervisor Platform (WHPX)", state: "missing", detail: "Not checked yet" }
        : whpx
          ? { id: "whpx", label: "Windows Hypervisor Platform (WHPX)", state: "error", detail: `${whpx.message} ${whpx.fix ?? ""}`.trim() }
          : { id: "whpx", label: "Windows Hypervisor Platform (WHPX)", state: "ok", detail: probe.accel?.message || "On, and the hypervisor is running" }
    );
    for (const artifact of WINDOWS_ANDROID_ARTIFACTS) {
      const ok = this.installed.get(artifact.id) === true;
      checks.push({ id: `win:${artifact.id}`, label: artifact.label, state: ok ? "ok" : "missing", detail: ok ? artifact.version : "Not installed", fixActionId: FIX_ACTIONS.sdk });
    }
    for (const name of ["expo-device-hub", "agent-device"] as const) {
      const ok = (name === "agent-device" ? this.toolVersions?.agent : this.toolVersions?.hub) === DEVICE_TOOL_VERSIONS[name];
      checks.push({ id: `tool:${name}`, label: name, state: ok ? "ok" : "missing", detail: ok ? DEVICE_TOOL_VERSIONS[name] : "Not installed", fixActionId: FIX_ACTIONS.sdk });
    }
    const gpu = probe ? windowsHostGpu(probe.gpus) : null;
    const graphics =
      this.goldenGpu === WINDOWS_HOST_GPU_MODE
        ? `${gpu?.name ?? "The GPU"} through the desktop session (-gpu host)${this.desktopSession() ? "" : "; it is not available now, so devices start cold without it"}`
        : this.goldenGpu === "angle_indirect"
          ? `${gpu?.name ?? "The GPU"} through Direct3D (ANGLE)`
          : this.goldenGpu
            ? "Software rendering (SwiftShader)"
            : gpu
              ? `${gpu.name}; the mode is chosen when the first device is prepared${this.desktopSession() ? "" : " (no desktop session: -gpu host is not tried)"}`
              : "No GPU found: software rendering";
    checks.push({ id: "gpu", label: "Graphics", state: "ok", detail: graphics });
    return markWorking([...checks, ...this.helperChecks()], this.working);
  }
}

function gib(bytes: number | null): string {
  return bytes === null ? "unknown" : `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}
