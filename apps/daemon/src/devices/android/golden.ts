/**
 * A profile's golden snapshot: one writable cold boot of its AVD, wait for
 * `sys.boot_completed`, wait for the first-boot work to settle (a fresh AVD burns 200–400 % CPU
 * for ~3.5 min), apply the guest settings every lease wants (animations off, screen never off,
 * error dialogs hidden), pre-install agent-device's helper APKs, then `adb emu kill`, which saves
 * `default_boot`. Leases then boot read-only from it in seconds. Made lazily, the first time a
 * profile is opened (or on an explicit setup action).
 */

import { join } from "node:path";

import type { DeviceProfile } from "@orquester/api";

import type { DeviceHostProgress } from "../host.ts";
import { avdName, CUTOUT_FILL_LOOKUP, CUTOUT_RECT_LOOKUP, cutoutOverlayPlan, cutoutSpecInDp } from "./avd-config.ts";
import { emulatorLogFailure, type EmulatorLaunch, findQemuPid, type KvmMode, type ProcessMarker, readEmulatorLog, serialOf, signalLauncher, spawnEmulator, stopEmulator, waitForBootCompleted } from "./emulator.ts";
import { type ExecFn, lastLine } from "./exec.ts";
import { type DeviceExecutor, LOCAL_EXECUTOR } from "./executor.ts";
import { delay, isProcessAlive } from "./procs.ts";

/** Guest settings baked into every golden snapshot ({@link LEASE_BOOT_SCRIPT} re-applies only the animations). */
export const GUEST_SETTINGS_SCRIPT = [
  "settings put global window_animation_scale 0",
  "settings put global transition_animation_scale 0",
  "settings put global animator_duration_scale 0",
  "settings put system screen_off_timeout 2147483647",
  "settings put global hide_error_dialogs 1",
  "svc power stayon true",
  "input keyevent KEYCODE_WAKEUP"
].join("; ");

const ANIMATIONS_OFF_SCRIPT = GUEST_SETTINGS_SCRIPT.split("; ").slice(0, 3).join("; ");

/**
 * Dismiss what a loaded first boot leaves on screen: `hide_error_dialogs` only stops NEW error
 * dialogs, and a "System UI isn't responding" dialog raised while the boot was still settling would
 * otherwise be saved into the snapshot and greet every lease (error dialogs close on this broadcast).
 */
export const CLOSE_SYSTEM_DIALOGS_SCRIPT = "am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS";

/** Run after each lease boot: the animations off again, and any dialog an older snapshot kept closed. */
export const LEASE_BOOT_SCRIPT = `${ANIMATIONS_OFF_SCRIPT}; ${CLOSE_SYSTEM_DIALOGS_SCRIPT}`;

/** Settle: CPU of the emulator (in % of one core) under this for two windows in a row. */
export const SETTLE_CPU_PERCENT = 60;
export const SETTLE_WINDOW_MS = 10_000;
export const SETTLE_MAX_MS = 5 * 60_000;
/** How long a golden cold boot may take to reach `sys.boot_completed` (absent `bootTimeoutMs`). */
export const GOLDEN_BOOT_TIMEOUT_MS = 10 * 60_000;
const CLOCK_TICKS = 100;

export interface GoldenDeps {
  exec: ExecFn;
  sdk: string;
  avdHome: string;
  logs: string;
  env: NodeJS.ProcessEnv;
  kvm: KvmMode;
  /** A console/gRPC port pair reserved for this boot; `release` frees it. */
  reservePorts(): Promise<{ consolePort: number; grpcPort: number; release(): void }>;
  /** Record the running golden boot (orphan reaping after a crash), and that it ended; `stopped` false: it may still run. */
  track(record: { serial: string; pid: number; pgid: number; consolePort: number; grpcPort: number; logPath: string; startTicks?: number }): Promise<void>;
  untrack(serial: string, stopped: boolean): Promise<void>;
  /** agent-device's helper APKs to pre-install (best effort; paths where the emulator runs). */
  helperApks: readonly string[];
  logger: Pick<Console, "info" | "warn" | "error">;
  /** This host's process marker: only processes carrying it are ever signalled. */
  marker: ProcessMarker;
  /** Where it runs (absent: this machine). */
  executor?: DeviceExecutor;
  /** The GPU mode to boot and snapshot with (absent: the emulator module's default). */
  gpu?: string;
  /**
   * Save a named snapshot (`adb emu avd snapshot save <name>`, box hosts' `orq-golden`, the
   * device cache's layout) instead of `default_boot` on `emu kill`.
   */
  snapshotName?: string;
  /** How long the cold boot may take (absent: 10 minutes). */
  bootTimeoutMs?: number;
  /**
   * The density of the device definition the AVD was made from (avdmanager's `hw.lcd.density`):
   * the system image's cutout is in pixels of that panel. When the framebuffer's density differs,
   * the snapshot gets the cutout in dp ({@link fixDisplayCutout}). Absent: kept as it is.
   */
  cutoutDensity?: number;
  /** The AVD's framebuffer density (`hw.lcd.density` after the patch). */
  density?: number;
  /**
   * Once booted and settled (the home screen drawn), before anything is changed: reject when the
   * boot does not render as it must (a `host` GPU boot that fell back to a software rasterizer or
   * draws nothing); the attempt then fails and is cleaned up.
   */
  checkRender?(serial: string, signal: AbortSignal): Promise<void>;
}

/** How long a restarted SystemUI gets to draw its status bar and cutout before going on. */
export const SYSTEM_UI_SETTLE_MS = 5_000;
/** The guest command that prints SystemUI's pid (its restart is a new pid). */
export const SYSTEM_UI_PIDOF = "pidof com.android.systemui";
/** How often, and how many times, a killed SystemUI is looked for again. */
export const SYSTEM_UI_POLL = Object.freeze({ tries: 60, intervalMs: 500 });

/**
 * Re-express the running device's display cutout in dp: the system image's device emulation
 * overlay (`com.android.internal.emulation.<device>`) defines it in pixels of the real panel, so
 * on a scaled framebuffer the camera hole lands off-centre. Reads `cutoutSpec` from `dumpsys
 * display`, fabricates `config_mainBuiltInDisplayCutout` in dp — with the overlay's rect
 * approximation in dp and its fill, so the hole is drawn whole — (needs `adb root`, Google APIs
 * images allow it; `adb unroot` after), disables the pixel one, and restarts SystemUI so it draws
 * the new hole. Resolves what it did.
 */
export async function fixDisplayCutout(input: { exec: ExecFn; adb: string; env: NodeJS.ProcessEnv; serial: string; cutoutDensity: number; signal: AbortSignal }): Promise<"kept" | "fixed"> {
  const { exec, adb, env, serial, signal } = input;
  const adbRun = (args: string[], timeoutMs = 30_000) => exec(adb, ["-s", serial, ...args], { env, signal, timeoutMs });
  const shell = (command: string) => adbRun(["shell", command]);
  const spec = /cutoutSpec=\{([^}]*)\}/.exec((await shell("dumpsys display")).stdout)?.[1]?.trim() ?? "";
  const dp = cutoutSpecInDp(spec, input.cutoutDensity);
  if (!dp) return "kept";
  if (/'/.test(dp)) throw new Error("unexpected cutout spec");
  const overlayList = (await shell("cmd overlay list")).stdout;
  const root = await adbRun(["root"]);
  if (root.exitCode !== 0 || /cannot run as root/i.test(root.stdout + root.stderr)) throw new Error(`adb root failed: ${lastLine(root)}`);
  await delay(1_000, signal);
  await adbRun(["wait-for-device"], 60_000);
  try {
    // What the emulation overlay also sets for the hole, read before it goes: the rect SystemUI
    // sizes its cutout window by (left out, the hole is drawn cut in half) and the fill (left out,
    // no hole is drawn at all). The device-cache workflow runs the same plan (`avd-tuning.mjs`).
    const rect = (await shell(CUTOUT_RECT_LOOKUP)).stdout;
    const fill = (await shell(CUTOUT_FILL_LOOKUP)).stdout;
    const plan = cutoutOverlayPlan({ dp, rect, fill, density: input.cutoutDensity, overlayList });
    for (const command of plan.fabricate) {
      const made = await shell(command);
      if (made.exitCode !== 0 || /error|exception/i.test(made.stdout + made.stderr)) throw new Error(`fabricating the cutout overlay failed: ${lastLine(made)}`);
    }
    for (const command of plan.disable) await shell(command);
    for (const command of plan.enable) {
      const enabled = await shell(command);
      if (enabled.exitCode !== 0 || /exception/i.test(enabled.stdout + enabled.stderr)) throw new Error(`enabling the cutout overlay failed: ${lastLine(enabled)}`);
    }
    // SystemUI keeps drawing the hole it drew at boot (the pixel one) until it starts again.
    const systemUi = async () => (await shell(SYSTEM_UI_PIDOF)).stdout.trim();
    const before = await systemUi();
    if (before) {
      await shell(`kill ${before.split(/\s+/)[0]}`);
      for (let tries = 0; tries < SYSTEM_UI_POLL.tries; tries++) {
        await delay(SYSTEM_UI_POLL.intervalMs, signal);
        const now = await systemUi();
        if (now && now !== before) break;
      }
      await delay(SYSTEM_UI_SETTLE_MS, signal);
    }
  } finally {
    await adbRun(["unroot"]).catch(() => undefined);
    await delay(1_000, signal);
    await adbRun(["wait-for-device"], 60_000).catch(() => undefined);
  }
  // The display picks the new spec up at once.
  for (let tries = 0; tries < 10; tries++) {
    if (/cutoutSpec=\{[^}]*@dp/.test((await shell("dumpsys display")).stdout)) return "fixed";
    await delay(500, signal);
  }
  throw new Error("the display did not take the dp cutout");
}

/** Where a golden snapshot lands (`snapshots/<name>/snapshot.pb`). */
export function goldenSnapshotFile(avdHome: string, profileId: string, snapshotName = "default_boot"): string {
  return join(avdHome, `${avdName(profileId)}.avd`, "snapshots", snapshotName, "snapshot.pb");
}

/** CPU use of `pid` over `windowMs`, in % of one core; null when it exited. */
export async function sampleCpuPercent(pid: number, windowMs: number, signal: AbortSignal, executor: Pick<DeviceExecutor, "procStat"> = LOCAL_EXECUTOR): Promise<number | null> {
  const before = await executor.procStat(pid);
  await delay(windowMs, signal);
  const after = await executor.procStat(pid);
  if (!before || !after) return null;
  return ((after.cpuTicks - before.cpuTicks) / CLOCK_TICKS / (windowMs / 1000)) * 100;
}

/** Wait until two windows in a row are under the threshold, or `maxMs` passed. Resolves whether it settled. */
export async function waitForSettle(
  sample: () => Promise<number | null>,
  options: { maxMs: number; threshold: number; onSample?: (percent: number) => void }
): Promise<boolean> {
  const deadline = Date.now() + options.maxMs;
  let quiet = 0;
  while (Date.now() < deadline) {
    const percent = await sample();
    if (percent === null) throw new Error("exited while settling");
    options.onSample?.(percent);
    quiet = percent < options.threshold ? quiet + 1 : 0;
    if (quiet >= 2) return true;
  }
  return false;
}

/** Make `profile`'s golden snapshot. The caller holds the profile's lock (no other instance of the AVD runs). */
export async function createGoldenSnapshot(profile: DeviceProfile, deps: GoldenDeps, signal: AbortSignal, onProgress: (progress: DeviceHostProgress) => void): Promise<void> {
  const step = `snapshot:${profile.id}`;
  const label = `Preparing ${profile.label} for first use`;
  const report = (detail: string, percent?: number) => onProgress({ step, label, state: "running", detail, ...(percent !== undefined ? { percent } : {}) });
  const x = deps.executor ?? LOCAL_EXECUTOR;
  const ports = await deps.reservePorts();
  const serial = serialOf(ports.consolePort);
  const logPath = join(deps.logs, `golden-${profile.id}.log`);
  const adb = join(deps.sdk, "platform-tools", "adb");
  const launch: EmulatorLaunch = {
    avd: avdName(profile.id),
    consolePort: ports.consolePort,
    grpcPort: ports.grpcPort,
    golden: true,
    ...(deps.gpu ? { gpu: deps.gpu } : {}),
    ...(deps.snapshotName ? { snapshot: deps.snapshotName } : {})
  };
  let pid: number | null = null;
  let pgid: number | null = null;
  let saved = false;
  let startTicks: number | null = null;
  const started = Date.now();
  try {
    report("Cold-booting the emulator", 5);
    await deps.exec(adb, ["start-server"], { env: deps.env, timeoutMs: 30_000 });
    pgid = (await spawnEmulator({ sdk: deps.sdk, env: deps.env, kvm: deps.kvm, launch, logPath, executor: x })).pgid;
    for (let tries = 0; tries < 150 && pid === null; tries++) {
      pid = await findQemuPid(pgid, x);
      if (pid === null) {
        if (!(await isProcessAlive(pgid, x))) break;
        await delay(200, signal);
      }
    }
    if (pid === null) throw new Error(`the emulator did not start (see ${logPath})`);
    startTicks = (await x.procStat(pid))?.startTicks ?? null;
    await deps.track({ serial, pid, pgid, consolePort: ports.consolePort, grpcPort: ports.grpcPort, logPath, ...(startTicks !== null ? { startTicks } : {}) });
    const qemu = pid;
    await waitForBootCompleted({
      exec: deps.exec,
      adb,
      env: deps.env,
      serial,
      alive: () => isProcessAlive(qemu, x),
      failed: async () => emulatorLogFailure(await readEmulatorLog(x, logPath)),
      signal,
      timeoutMs: deps.bootTimeoutMs ?? GOLDEN_BOOT_TIMEOUT_MS
    });
    deps.logger.info(`[devices] golden ${profile.id}: booted in ${Math.round((Date.now() - started) / 1000)} s`);
    report("Waiting for first-boot work to settle", 25);
    const settleStart = Date.now();
    const settled = await waitForSettle(() => sampleCpuPercent(qemu, SETTLE_WINDOW_MS, signal, x), {
      maxMs: SETTLE_MAX_MS,
      threshold: SETTLE_CPU_PERCENT,
      onSample: (percent) => {
        const elapsed = Date.now() - settleStart;
        report(`Settling (emulator CPU ${Math.round(percent)} %)`, 25 + Math.min(55, Math.round((elapsed / SETTLE_MAX_MS) * 55)));
      }
    });
    deps.logger.info(`[devices] golden ${profile.id}: ${settled ? "settled" : "did not settle"} after ${Math.round((Date.now() - settleStart) / 1000)} s`);
    if (deps.checkRender) await deps.checkRender(serial, signal);
    report("Applying settings", 82);
    const settings = await deps.exec(adb, ["-s", serial, "shell", GUEST_SETTINGS_SCRIPT], { env: deps.env, signal, timeoutMs: 60_000 });
    if (settings.exitCode !== 0) throw new Error(`applying guest settings failed: ${lastLine(settings)}`);
    if (deps.cutoutDensity !== undefined && deps.density !== undefined && deps.cutoutDensity !== deps.density) {
      // Best effort: a cutout left in pixels only misplaces the camera hole.
      const how = await fixDisplayCutout({ exec: deps.exec, adb, env: deps.env, serial, cutoutDensity: deps.cutoutDensity, signal }).catch((error: unknown) => {
        deps.logger.warn(`[devices] golden ${profile.id}: the display cutout stays in pixels: ${error instanceof Error ? error.message : String(error)}`);
        return "failed";
      });
      deps.logger.info(`[devices] golden ${profile.id}: display cutout ${how}`);
    }
    for (const apk of deps.helperApks) {
      if (!(await x.exists(apk))) continue;
      const installed = await deps.exec(adb, ["-s", serial, "install", "-r", "-g", apk], { env: deps.env, signal, timeoutMs: 120_000 });
      if (installed.exitCode !== 0) deps.logger.warn(`[devices] golden ${profile.id}: pre-installing ${apk} failed: ${lastLine(installed)}`);
    }
    await delay(3_000, signal);
    const closed = await deps.exec(adb, ["-s", serial, "shell", CLOSE_SYSTEM_DIALOGS_SCRIPT], { env: deps.env, signal, timeoutMs: 30_000 });
    if (closed.exitCode !== 0) deps.logger.warn(`[devices] golden ${profile.id}: closing system dialogs failed: ${lastLine(closed)}`);
    await delay(1_000, signal);
    report("Saving the snapshot", 90);
    if (deps.snapshotName) {
      const save = await deps.exec(adb, ["-s", serial, "emu", "avd", "snapshot", "save", deps.snapshotName], { env: deps.env, signal, timeoutMs: 180_000 });
      if (save.exitCode !== 0 || /KO/.test(save.stdout)) throw new Error(`saving the ${deps.snapshotName} snapshot failed: ${lastLine(save) || `exit ${save.exitCode}`}`);
    }
    const how = await stopEmulator({ exec: deps.exec, adb, env: deps.env, serial, pid: qemu, pgid, marker: deps.marker, startTicks, graceMs: 180_000, executor: x });
    // A named snapshot is already saved: how the emulator stopped does not matter.
    if ((!deps.snapshotName && how !== "emu-kill") || !(await x.exists(goldenSnapshotFile(deps.avdHome, profile.id, deps.snapshotName)))) {
      throw new Error(`the snapshot was not saved (the emulator stopped by ${how}; see ${logPath})`);
    }
    deps.logger.info(`[devices] golden ${profile.id}: saved after ${Math.round((Date.now() - started) / 1000)} s in total`);
    saved = true;
  } finally {
    let stopped = true;
    if (!saved && pid !== null) stopped = await stopEmulator({ exec: deps.exec, adb, env: deps.env, serial, pid, pgid, marker: deps.marker, startTicks, graceMs: 5_000, executor: x }).then(() => true, () => false);
    else if (!saved && pgid !== null) await signalLauncher(x, pgid, deps.marker, "SIGKILL").catch(() => false);
    await deps.untrack(serial, stopped).catch(() => undefined);
    ports.release();
  }
}
