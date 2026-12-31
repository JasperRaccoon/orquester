import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import fsPromises, { copyFile, mkdir, mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { Readable } from "node:stream";
import test from "node:test";
import { setImmediate } from "node:timers/promises";

import { ANDROID_SYSTEM_IMAGE, DEFAULT_DEVICES_SETTINGS, deviceProfile, type DevicesSettings } from "@orquester/api";
import type { StoredDeviceLease } from "@orquester/config";

import { write as touch } from "../../fs-testing.ts";
import type { ExecFn } from "../android/exec.ts";
import { LOCAL_EXECUTOR } from "../android/executor.ts";
import { isProcessAlive, readEnviron, waitForExit } from "../android/procs.ts";
import { readHostState, writeHostState } from "../android/state.ts";
import { createDeviceToolchain, DEVICE_TOOL_VERSIONS } from "../toolchain/index.ts";
import { testLease } from "../testing.ts";
import { LocalAndroidHost } from "./local-android.ts";

const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };

interface Harness {
  appDir: string;
  host: LocalAndroidHost;
  exec: string[][];
  leases: StoredDeviceLease[];
  /** serial → process, for the fake `adb emu kill`. */
  emulators: Map<string, ChildProcess>;
}

async function withHost(options: { java?: boolean; sdk?: boolean }, run: (h: Harness) => Promise<void>): Promise<void> {
  const appDir = await mkdtemp(join(tmpdir(), "orq-devices-local-"));
  const calls: string[][] = [];
  const emulators = new Map<string, ChildProcess>();
  const exec: ExecFn = async (command, args) => {
    const name = command.split("/").at(-1)!;
    calls.push([name, ...args]);
    if (name === "ffmpeg") return { exitCode: 0, stdout: " V....D libx264  libx264 H.264", stderr: "" };
    if (name === "java") return options.java === false ? { exitCode: -1, stdout: "", stderr: "ENOENT" } : { exitCode: 0, stdout: "", stderr: 'openjdk version "17"' };
    if (name === "adb" && args[2] === "emu" && args[3] === "kill") {
      emulators.get(args[1]!)?.kill("SIGTERM");
      return { exitCode: 0, stdout: "OK", stderr: "" };
    }
    if (name === "avdmanager") {
      const path = args[args.indexOf("--path") + 1]!;
      await touch(join(path, "config.ini"), "avd.id=<build>\nhw.lcd.width=1080\nhw.lcd.height=2424\n");
      await touch(join(dirname(path), `${args[args.indexOf("--name") + 1]}.ini`), "");
      return { exitCode: 0, stdout: "", stderr: "" };
    }
    return { exitCode: 0, stdout: "", stderr: "" };
  };
  const settings: DevicesSettings = { ...DEFAULT_DEVICES_SETTINGS, android: { ...DEFAULT_DEVICES_SETTINGS.android, enabled: true, profiles: ["pixel-9"] } };
  const leases: StoredDeviceLease[] = [];
  const toolchain = createDeviceToolchain({ appDir, env: { PATH: process.env.PATH }, exec, nodePath: process.execPath, npmCli: null });
  if (options.sdk) {
    const sdk = toolchain.layout.sdk;
    for (const file of ["cmdline-tools/latest/bin/sdkmanager", "cmdline-tools/latest/bin/avdmanager", "platform-tools/adb", "emulator/emulator", `${ANDROID_SYSTEM_IMAGE.split(";").join("/")}/system.img`]) await touch(join(sdk, file));
  }
  const host = new LocalAndroidHost(
    { toolchain, logger: quiet, exec, probeKvm: async () => ({ access: "direct" }) },
    { settings: () => settings, activeLeases: () => leases }
  );
  try {
    await run({ appDir, host, exec: calls, leases, emulators });
  } finally {
    await host.dispose();
    for (const child of emulators.values()) child.kill("SIGKILL");
    await rm(appDir, { recursive: true, force: true });
  }
}

const lease = (id: string, deviceId: string) => testLease({ id, deviceId });

/** A stand-in emulator: `sleep` renamed so its comm reads like QEMU, with the appdir marker in its environment. */
async function fakeEmulator(appDir: string, avdHome: string): Promise<ChildProcess> {
  const binary = join(appDir, "bin", "qemu-system-x86_64");
  await mkdir(dirname(binary), { recursive: true });
  await copyFile("/bin/sleep", binary).catch(() => undefined);
  const child = spawn(binary, ["60"], { env: { ANDROID_AVD_HOME: avdHome }, stdio: "ignore", detached: true });
  await once(child, "spawn");
  // The kernel fills in a new process's environment a moment after "spawn"; until then it reads as empty.
  while ((await readEnviron(child.pid!))?.size === 0) await setImmediate();
  return child;
}

test("readiness: a fresh appdir needs setup, with a fix action per installable item", async () => {
  await withHost({}, async ({ host }) => {
    assert.equal(host.state().status, "needs-setup");
    const readiness = await host.refreshReadiness();
    assert.equal(readiness.ready, false);
    const byId = new Map(readiness.checks.map((check) => [check.id, check]));
    assert.equal(byId.get("kvm")!.state, "ok");
    assert.equal(byId.get("ffmpeg")!.state, "ok");
    assert.equal(byId.get("android-sdk")!.fixActionId, "install-android-sdk");
    assert.equal(byId.get("avd:pixel-9")!.fixActionId, "create-avd:pixel-9");
    assert.equal(byId.get("tool:expo-device-hub")!.state, "missing");
    assert.equal(host.hubOrigin(), null);
    assert.equal(host.hubToken(), null);
    assert.equal(host.agentDeviceConfigPath(), null);
  });
});

test("setup: runs the asked fix actions, then names what is still missing; Java blocks SDK installs", async () => {
  await withHost({ sdk: true }, async ({ host }) => {
    await host.refreshReadiness();
    const progress: string[] = [];
    await assert.rejects(
      host.ensureReady(new AbortController().signal, (p) => progress.push(`${p.step}:${p.state}`), ["create-avd:pixel-9"]),
      (error: Error & { code?: string }) => error.code === "PLATFORM_NOT_READY" && /expo-device-hub/.test(error.message)
    );
    assert.deepEqual(progress, ["avd:pixel-9:running", "avd:pixel-9:done"]);
    assert.equal(host.readiness().checks.find((check) => check.id === "avd:pixel-9")!.state, "ok");
    assert.notEqual(host.state().status, "installing");
  });
  await withHost({ java: false }, async ({ host }) => {
    await host.refreshReadiness();
    await assert.rejects(host.ensureReady(new AbortController().signal, () => undefined, ["install-android-sdk"]), /Java 17/);
  });
});

test("boot: refused while the host is not ready, and for iOS profiles", async () => {
  await withHost({}, async ({ host }) => {
    await host.refreshReadiness();
    const profile = { id: "pixel-9", platform: "android" as const, label: "Pixel 9", formFactor: "phone" as const, os: "Android 15" };
    await assert.rejects(host.boot({ leaseId: "L", profile, fresh: true }, new AbortController().signal), { code: "PLATFORM_NOT_READY" });
    await assert.rejects(host.boot({ leaseId: "L", profile: { ...profile, platform: "ios" }, fresh: true }, new AbortController().signal), { code: "INVALID_ARGUMENT" });
    await assert.rejects(host.run("simctl", ["list"]), { code: "INVALID_ARGUMENT" });
  });
});

test("restart: reattach to an emulator a live lease holds, reap one no lease holds and a stray; release stops it", async () => {
  await withHost({}, async ({ appDir, host, leases, emulators }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const kept = await fakeEmulator(appDir, avd.avd);
    const orphan = await fakeEmulator(appDir, avd.avd);
    const stray = await fakeEmulator(appDir, avd.avd);
    const foreign = await fakeEmulator(appDir, "/some/other/appdir/avd");
    emulators.set("emulator-5586", kept);
    emulators.set("emulator-5588", orphan);
    emulators.set("foreign", foreign);
    try {
      const record = (serial: string, pid: number, leaseId: string) => ({ serial, pid, pgid: pid, consolePort: Number(serial.slice(9)), grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId, golden: false, startedAt: "", logPath: "" });
      await mkdir(dirname(avd.stateFile), { recursive: true });
      await writeHostState(avd.stateFile, {
        version: 1,
        hub: { pid: 999_999, port: 1, startedAt: "" },
        emulators: [record("emulator-5586", kept.pid!, "live"), record("emulator-5588", orphan.pid!, "released")],
        extra: { future: 1 }
      });
      leases.push(lease("live", "emulator-5586"));
      await host.reattach();
      assert.equal(await isProcessAlive(kept.pid!), true);
      assert.equal(await waitForExit(orphan.pid!, 5_000), true, "the orphan was stopped");
      assert.equal(await waitForExit(stray.pid!, 15_000), true, "the stray was stopped");
      assert.equal(await isProcessAlive(foreign.pid!), true, "another appdir's emulator is left alone");
      const state = await readHostState(avd.stateFile);
      assert.deepEqual(state.emulators.map((entry) => entry.serial), ["emulator-5586"]);
      assert.equal(state.hub, null);
      assert.deepEqual(state.extra, { future: 1 });
      assert.equal(host.capacity().used, 1);
      const devices = await host.listDevices();
      assert.deepEqual(devices.map((device) => [device.id, device.booted, device.leaseId]), [["emulator-5586", true, "live"]]);
      await host.release(lease("other", "emulator-5586"), { shutdown: true });
      assert.equal(await isProcessAlive(kept.pid!), true, "another lease's release leaves it");
      await host.release(lease("live", "emulator-5586"), { shutdown: true });
      assert.equal(await waitForExit(kept.pid!, 5_000), true);
      assert.equal(host.capacity().used, 0);
    } finally {
      for (const child of [kept, orphan, stray, foreign]) child.kill("SIGKILL");
    }
  });
});

test("an emulator that dies by itself is no longer listed and frees its slot", async () => {
  await withHost({}, async ({ appDir, host, leases, emulators }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const alive = await fakeEmulator(appDir, avd.avd);
    const dying = await fakeEmulator(appDir, avd.avd);
    emulators.set("emulator-5586", alive);
    emulators.set("emulator-5588", dying);
    const record = (serial: string, pid: number, leaseId: string) => ({ serial, pid, pgid: pid, consolePort: Number(serial.slice(9)), grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId, golden: false, startedAt: "", logPath: "" });
    await mkdir(dirname(avd.stateFile), { recursive: true });
    await writeHostState(avd.stateFile, { version: 1, hub: null, emulators: [record("emulator-5586", alive.pid!, "a"), record("emulator-5588", dying.pid!, "b")], extra: {} });
    leases.push(lease("a", "emulator-5586"), lease("b", "emulator-5588"));
    await host.reattach();
    assert.equal(host.capacity().used, 2);
    const exited = once(dying, "exit");
    dying.kill("SIGKILL");
    await exited;
    await host.start();
    assert.deepEqual((await host.listDevices()).map((device) => device.id), ["emulator-5586"]);
    assert.equal(host.capacity().used, 1);
    assert.deepEqual((await readHostState(avd.stateFile)).emulators.map((entry) => entry.serial), ["emulator-5586"]);
  });
});

test("a running emulator whose process cannot be read (out of file descriptors) keeps its slot and its lease", async (t) => {
  await withHost({}, async ({ appDir, host, leases, emulators }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const alive = await fakeEmulator(appDir, avd.avd);
    emulators.set("emulator-5586", alive);
    const pid = alive.pid!;
    const hub = { pid: 999_999, port: 1, startedAt: "" };
    await mkdir(dirname(avd.stateFile), { recursive: true });
    await writeHostState(avd.stateFile, {
      version: 1,
      hub,
      emulators: [{ serial: "emulator-5586", pid, pgid: pid, consolePort: 5586, grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId: "live", golden: false, startedAt: "", logPath: "" }],
      extra: {}
    });
    leases.push(lease("live", "emulator-5586"));
    const read = fsPromises.readFile;
    t.mock.method(fsPromises, "readFile", ((path, ...rest) =>
      String(path).startsWith("/proc/") ? Promise.reject(Object.assign(new Error("EMFILE: too many open files"), { code: "EMFILE" })) : read(path, ...rest)) as typeof read);
    syncBuiltinESMExports();
    try {
      // The records are kept; only the search for strays fails.
      await assert.rejects(host.reattach(), { code: "EMFILE" });
      await host.start();
    } finally {
      t.mock.restoreAll();
      syncBuiltinESMExports();
    }
    assert.deepEqual((await host.listDevices()).map((device) => [device.id, device.leaseId]), [["emulator-5586", "live"]]);
    assert.equal(await isProcessAlive(pid), true);
    await host.shutdown("emulator-5586");
    assert.deepEqual((await readHostState(avd.stateFile)).hub, hub, "a hub nobody could ask about stays recorded");
  });
});

test("a record that cannot be read at start stops, starts and overwrites nothing; it is read again and reattached to", async () => {
  await withHost({}, async ({ appDir, host, leases, emulators }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const running = await fakeEmulator(appDir, avd.avd);
    emulators.set("emulator-5586", running);
    leases.push(lease("live", "emulator-5586"));
    // A dir in its place: the read fails (EISDIR).
    await mkdir(avd.stateFile, { recursive: true });
    await assert.rejects(host.reattach(), { code: "EISDIR" });
    await host.start();
    await assert.rejects(host.ensureReady(new AbortController().signal, () => undefined, []), { code: "UNAVAILABLE", message: /cannot be read/ });
    assert.equal((await stat(avd.stateFile)).isDirectory(), true);
    assert.equal(await isProcessAlive(running.pid!), true);
    await rm(avd.stateFile, { recursive: true });
    await writeHostState(avd.stateFile, {
      version: 1,
      hub: null,
      emulators: [{ serial: "emulator-5586", pid: running.pid!, pgid: running.pid!, consolePort: 5586, grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId: "live", golden: false, startedAt: "", logPath: "" }],
      extra: {}
    });
    await host.start();
    assert.deepEqual((await host.listDevices()).map((device) => [device.id, device.leaseId]), [["emulator-5586", "live"]]);
    assert.equal(await isProcessAlive(running.pid!), true);
  });
});

test("an emulator whose stop failed holds no slot, and a later sample stops it", async (t) => {
  await withHost({}, async ({ appDir, host, leases, emulators }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const running = await fakeEmulator(appDir, avd.avd);
    emulators.set("emulator-5586", running);
    await mkdir(dirname(avd.stateFile), { recursive: true });
    await writeHostState(avd.stateFile, {
      version: 1,
      hub: null,
      emulators: [{ serial: "emulator-5586", pid: running.pid!, pgid: running.pid!, consolePort: 5586, grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId: "live", golden: false, startedAt: "", logPath: "" }],
      extra: {}
    });
    leases.push(lease("live", "emulator-5586"));
    await host.reattach();
    const read = fsPromises.readFile;
    t.mock.method(fsPromises, "readFile", ((path, ...rest) =>
      String(path).startsWith("/proc/") ? Promise.reject(Object.assign(new Error("EMFILE: too many open files"), { code: "EMFILE" })) : read(path, ...rest)) as typeof read);
    syncBuiltinESMExports();
    try {
      await assert.rejects(host.release(lease("live", "emulator-5586"), { shutdown: true }), { code: "EMFILE" });
    } finally {
      t.mock.restoreAll();
      syncBuiltinESMExports();
    }
    assert.equal(host.capacity().used, 0);
    assert.deepEqual(await host.listDevices(), []);
    assert.equal(await isProcessAlive(running.pid!), true);
    await host.start();
    assert.equal(await waitForExit(running.pid!, 5_000), true);
    assert.deepEqual((await readHostState(avd.stateFile)).emulators, []);
  });
});

test("teardown (plugin off): every emulator stops, then the hub, agent-device and the adb server; no boot starts after", async () => {
  await withHost({}, async ({ appDir, host, leases, emulators, exec }) => {
    const avd = createDeviceToolchain({ appDir, env: {}, npmCli: null }).layout;
    const kept = await fakeEmulator(appDir, avd.avd);
    emulators.set("emulator-5586", kept);
    try {
      await mkdir(dirname(avd.stateFile), { recursive: true });
      await writeHostState(avd.stateFile, {
        version: 1,
        hub: null,
        emulators: [{ serial: "emulator-5586", pid: kept.pid!, pgid: kept.pid!, consolePort: 5586, grpcPort: 8570, profile: "pixel-9", avd: "orq-pixel-9", leaseId: "live", golden: false, startedAt: "", logPath: "" }],
        extra: {}
      });
      leases.push(lease("live", "emulator-5586"));
      await host.reattach();
      assert.equal(host.capacity().used, 1);
      await host.teardown();
      assert.equal(await waitForExit(kept.pid!, 5_000), true, "the leased emulator was stopped too");
      assert.ok(exec.some((call) => call[0] === "adb" && call[1] === "kill-server"), "the adb server stops");
      assert.deepEqual((await readHostState(avd.stateFile)).emulators, []);
      await assert.rejects(host.boot({ leaseId: "late", profile: deviceProfile("pixel-9")!, fresh: true }, new AbortController().signal), /being turned off/);
    } finally {
      kept.kill("SIGKILL");
    }
  });
});

test("teardown while hub health is pending leaves no hub or later agent daemon", async (t) => {
  await withHost({ sdk: true }, async ({ appDir, host, exec }) => {
    const toolchain = createDeviceToolchain({ appDir, env: {}, npmCli: null });
    // The external SDK fixture makes a real marker through the normal toolchain entry point.
    const avdCreator = createDeviceToolchain({ appDir, env: {}, npmCli: null, exec: async (_command, args) => {
      const path = args[args.indexOf("--path") + 1]!;
      await touch(join(path, "config.ini"), "hw.lcd.width=1080\nhw.lcd.height=2424\n");
      await touch(join(dirname(path), `${args[args.indexOf("--name") + 1]}.ini`));
      return { exitCode: 0, stdout: "", stderr: "" };
    } });
    await avdCreator.ensureAvd("pixel-9", new AbortController().signal);
    for (const [name, entry] of [["agent-device", "node_modules/agent-device/bin/agent-device.mjs"], ["expo-device-hub", "node_modules/expo-device-hub/dist/server/cli.mjs"]] as const) {
      const root = join(toolchain.layout.tools, `${name}@${DEVICE_TOOL_VERSIONS[name]}`);
      await touch(join(root, entry));
      await touch(join(root, ".install-complete"));
      if (name === "expo-device-hub") await touch(join(root, "node_modules/expo-device-hub/vendor/serve-emu/vendor/scrcpy-server-v4.0"));
    }
    const child = await fakeEmulator(appDir, toolchain.layout.avd);
    let entered!: () => void;
    const checking = new Promise<void>((resolve) => { entered = resolve; });
    let release!: () => void;
    const healthy = new Promise<void>((resolve) => { release = resolve; });
    const spawnHub: typeof LOCAL_EXECUTOR.spawnDetached = async (_command, args) => {
      const port = Number(args[args.indexOf("--port") + 1]);
      await touch(join(toolchain.layout.hubState, `server-${port}.json`), JSON.stringify({ pid: child.pid, token: "fixture-token" }));
      return child.pid!;
    };
    t.mock.method(LOCAL_EXECUTOR, "spawnDetached", spawnHub);
    t.mock.method(globalThis, "fetch", async () => { entered(); await healthy; return new Response("ok"); });
    try {
      const starting = host.start();
      await checking;
      const stopping = host.teardown();
      release();
      await Promise.all([starting, stopping]);
      assert.equal(await waitForExit(child.pid!, 5_000), true);
      assert.equal((await readHostState(toolchain.layout.stateFile)).hub, null);
      assert.equal(host.agentDeviceConfigPath(), null);
      assert.ok(!exec.some((call) => call.includes("devices") && call.includes("--json")), "agent-device never started");
    } finally {
      release();
      child.kill("SIGKILL");
    }
  });
});

test("uploads land in their own 0700 dir with a safe name", async () => {
  await withHost({}, async ({ host, appDir }) => {
    const { path } = await host.uploadFile(Readable.from([Buffer.from("apk")]), "../../evil app.apk");
    const uploads = join(appDir, "daemon", "devices", "uploads");
    assert.ok(!relative(uploads, path).startsWith(".."));
    assert.notEqual(dirname(path), uploads);
    assert.equal(await readFile(path, "utf8"), "apk");
    assert.equal((await stat(dirname(path))).mode & 0o777, 0o700);
    assert.equal((await stat(path)).mode & 0o777, 0o600);
  });
});

test("agent-device: the pinned CLI under this node with the private env; refused until installed", async () => {
  await withHost({}, async ({ appDir, host }) => {
    assert.throws(() => host.agentDeviceCommand(), /not installed/);
    const toolchain = createDeviceToolchain({ appDir, env: {}, npmCli: null });
    const dir = join(toolchain.layout.tools, `agent-device@${DEVICE_TOOL_VERSIONS["agent-device"]}`);
    await touch(join(dir, "node_modules", "agent-device", "bin", "agent-device.mjs"));
    await touch(join(dir, ".install-complete"));
    const command = host.agentDeviceCommand();
    assert.equal(command.command, process.execPath);
    assert.deepEqual(command.args, [join(dir, "node_modules", "agent-device", "bin", "agent-device.mjs")]);
    assert.equal(command.env.ANDROID_ADB_SERVER_PORT, toolchain.env.ANDROID_ADB_SERVER_PORT);
    assert.equal(command.env.AGENT_DEVICE_STATE_DIR, toolchain.layout.agentDeviceState);
    assert.ok(Object.values(command.env).every((value) => typeof value === "string"));
  });
});
