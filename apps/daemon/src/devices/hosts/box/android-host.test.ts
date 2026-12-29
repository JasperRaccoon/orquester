import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, it } from "node:test";

import { DEFAULT_DEVICES_SETTINGS, deviceProfile, type DevicesSettings } from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import { disconnectedError } from "../../../boxes/client/mux.ts";
import { LOCAL_EXECUTOR } from "../../android/executor.ts";
import type { DeviceToolchain } from "../../toolchain/index.ts";
import { isProcessAlive, waitForExit } from "../../android/procs.ts";
import { testLease } from "../../testing.ts";
import { BoxAndroidHost, type BoxAndroidHostDeps } from "./android-host.ts";
import { androidRentalSpec, boxAvdState, boxGolden } from "./android-remote.ts";
import { createFakeLinuxBox, type FakeLinuxBox, type FakeLinuxBoxOptions } from "./android-testing.ts";

const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };
const profile = deviceProfile("pixel-9")!;

function linuxRecord(overrides: Partial<StoredBox> = {}): StoredBox {
  return {
    id: "linux-box",
    purpose: "device-host",
    kind: "linux",
    provider: "blacksmith",
    region: "blacksmith",
    size: "16vcpu",
    sizeLabel: "16 vCPU x64 · 64 GB",
    name: "orq-linux-box",
    os: "linux",
    kvm: true,
    hourlyUsd: 1.92,
    createdAt: "2026-10-27T10:00:00.000Z",
    readyAt: "2026-10-27T10:00:00.000Z",
    state: "ready",
    ...overrides
  } as StoredBox;
}

const lease = (id: string, deviceId: string | null = null) => testLease({ id, hostId: "box:linux-box", deviceId });

interface Harness {
  box: FakeLinuxBox;
  appDir: string;
  leases: StoredDeviceLease[];
  settings: DevicesSettings;
  record: StoredBox;
  make(overrides?: Partial<BoxAndroidHostDeps>): BoxAndroidHost;
}

const cleanups: (() => Promise<void>)[] = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0)) await cleanup();
});

async function harness(options: FakeLinuxBoxOptions = {}, recordOverrides: Partial<StoredBox> = {}): Promise<Harness> {
  const box = await createFakeLinuxBox({ ...options, provider: recordOverrides.provider === "byo" ? "byo" : "blacksmith" });
  const appDir = await mkdtemp(join(tmpdir(), "orq-android-box-app-"));
  const cliPath = join(appDir, "agent-device.mjs");
  await writeFile(cliPath, "");
  cleanups.push(async () => {
    await box.cleanup();
    await rm(appDir, { recursive: true, force: true });
  });
  const leases: StoredDeviceLease[] = [];
  const settings: DevicesSettings = { ...DEFAULT_DEVICES_SETTINGS, android: { ...DEFAULT_DEVICES_SETTINGS.android, enabled: true, profiles: ["pixel-9"] } };
  const record = linuxRecord(recordOverrides);
  const h: Harness = {
    box,
    appDir,
    leases,
    settings,
    record,
    make: (overrides = {}) => {
      const host = new BoxAndroidHost({
        boxId: "linux-box",
        kind: "box",
        label: "Android host (Blacksmith, 16 vCPU x64)",
        appDir,
        record: () => h.record,
        connection: () => box.connection,
        settings: () => settings,
        activeLeases: () => leases,
        logger: quiet,
        toolchain: { toolBin: () => cliPath } as unknown as DeviceToolchain,
        ...overrides
      });
      // A failed test still stops what its host started (forwards, the hub, emulators).
      cleanups.unshift(() => host.teardown().catch(() => undefined));
      return host;
    }
  };
  return h;
}

const signal = () => AbortSignal.timeout(60_000);

describe("BoxAndroidHost (fake Linux box)", { concurrency: false }, () => {
  it("prepares a box the device caches restored: nothing installed, hub and agent-device forwarded, the token in no argv or env", async () => {
    const h = await harness({ memAvailableBytes: 4 * 1024 ** 3 });
    const host = h.make();
    const steps: string[] = [];
    await host.prepare(h.box.connection, signal(), (progress) => steps.push(`${progress.step}:${progress.state}`));
    assert.equal(host.state().status, "ready");
    assert.equal(host.readiness().ready, true, JSON.stringify(host.readiness().checks.filter((check) => check.state !== "ok")));
    assert.equal(host.cacheState(), "hit");
    assert.deepEqual(host.streamCapabilities(), { iosH264: false });
    assert.ok(steps.includes("tools:skipped") && steps.includes("android-sdk:skipped"));
    // Nothing installed: no npm, sdkmanager, avdmanager or apt.
    assert.ok(!h.box.execs.some((args) => /npm ci|npm install|sdkmanager|avdmanager|apt-get install/.test(args.join(" "))), h.box.execs.map((a) => a.join(" ")).join("\n"));
    assert.deepEqual({ used: host.capacity().used, total: host.capacity().total }, { used: 0, total: 0 });
    // The hub, through its forward, wants its token.
    const origin = host.hubOrigin()!;
    const token = host.hubToken()!;
    assert.match(origin, /^http:\/\/127\.0\.0\.1:\d+$/);
    assert.equal((await fetch(`${origin}/api/devices`)).status, 401);
    assert.equal((await fetch(`${origin}/api/devices`, { headers: { authorization: `Bearer ${token}` } })).status, 200);
    // Secrets: never in an argument or an env value of any command; the hub log is redacted.
    const config = host.agentDeviceConfigPath()!;
    assert.equal((await stat(config)).mode & 0o777, 0o600);
    const agentToken = (JSON.parse(await readFile(config, "utf8")) as { daemonAuthToken: string; daemonBaseUrl: string }).daemonAuthToken;
    for (const secret of [token, agentToken]) {
      assert.ok(!h.box.execs.some((args) => args.some((arg) => arg.includes(secret))));
      assert.ok(!h.box.envValues.some((value) => value.includes(secret)));
    }
    const hubLog = await readFile(join(h.box.root, "logs", "hub.log"), "utf8");
    assert.ok(hubLog.includes("token=<redacted>") && !hubLog.includes(token));
    await assert.rejects(
      host.boot({ leaseId: "no-memory", profile, fresh: true }, signal()),
      { code: "DEVICE_CAPACITY", status: 503 }
    );
    assert.deepEqual(await h.box.emulatorArgs(), [], "a refused boot never starts an emulator");
    await host.teardown();
  });

  it("boots read-only instances from orq-golden with its GPU mode; adb runs with the box's private env; release stops them", async () => {
    const h = await harness({ cacheGpu: "swangle_indirect" });
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    assert.deepEqual({ used: host.capacity().used, total: host.capacity().total }, { used: 0, total: 8 }, "the fake box's 16 CPUs and 64 GiB provide eight slots");
    const [a, b] = await Promise.all(
      ["lease-a", "lease-b"].map(async (id) => {
        h.leases.push(lease(id));
        const result = await host.boot({ leaseId: id, profile, fresh: true }, signal());
        h.leases.find((entry) => entry.id === id)!.deviceId = result.deviceId;
        return result;
      })
    );
    assert.notEqual(a!.deviceId, b!.deviceId);
    assert.deepEqual(a!.stream, { kind: "serve-emu", deviceParam: a!.deviceId });
    const args = await h.box.emulatorArgs();
    assert.equal(args.length, 2);
    for (const line of args) {
      assert.match(line, /^-read-only -avd orq-pixel-9 /);
      assert.match(line, /-gpu swangle_indirect/);
      assert.match(line, /-snapshot orq-golden -no-snapshot-save$/);
    }
    assert.equal(host.capacity().used, 2);
    const prop = await host.run("adb", ["-s", a!.deviceId, "shell", "getprop", "sys.boot_completed"]);
    assert.equal(prop.stdout.trim(), "1");
    await assert.rejects(host.run("simctl", ["list"]), /no simctl/);
    const devices = await host.listDevices();
    assert.deepEqual(devices.filter((device) => device.booted).map((device) => device.leaseId).sort(), ["lease-a", "lease-b"]);
    const pidOf = async (serial: string) => Number(await readFile(join(h.box.root, `emu-${serial.slice(9)}.pid`), "utf8"));
    const pidA = await pidOf(a!.deviceId);
    await host.release(h.leases[0]!);
    assert.equal(await waitForExit(pidA, 5_000), true);
    assert.equal(host.capacity().used, 1);
    // A stale lease cannot stop another current lease using the same serial.
    const pidB = await pidOf(b!.deviceId);
    await host.release({ ...lease("lost-one"), deviceId: b!.deviceId, state: "lost" });
    assert.equal(await isProcessAlive(pidB), true, "the current lease emulator survives a stale release");
    await host.teardown();
    assert.equal(host.capacity().used, 0);
  });

  it("an emulator whose stop failed holds no slot, and a later sample stops it", async (t) => {
    t.mock.timers.enable({ apis: ["setInterval"] });
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    h.leases.push(lease("lease-s"));
    const { deviceId } = await host.boot({ leaseId: "lease-s", profile, fresh: true }, signal());
    const pid = Number(await readFile(join(h.box.root, `emu-${deviceId.slice(9)}.pid`), "utf8"));
    const exec = h.box.connection.exec;
    h.box.connection.exec = (spec) => (spec.args?.[0] === `/proc/${pid}/stat` ? exec({ command: "/bin/sh", args: ["-c", "exit 137"] }) : exec(spec));
    await assert.rejects(host.release({ ...h.leases[0]!, deviceId }), /reading the box failed/);
    h.box.connection.exec = exec;
    assert.equal(host.capacity().used, 0);
    assert.deepEqual((await host.listDevices()).filter((device) => device.booted), []);
    assert.equal(await isProcessAlive(pid), true);
    t.mock.timers.tick(15_000);
    assert.equal(await waitForExit(pid, 10_000), true);
    await host.teardown();
  });

  it("boots cold when the snapshot does not load", async () => {
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    await h.box.failSnapshotLoads();
    h.leases.push(lease("lease-c"));
    const result = await host.boot({ leaseId: "lease-c", profile, fresh: true }, signal());
    const args = await h.box.emulatorArgs();
    assert.equal(args.length, 2);
    assert.match(args[0]!, /-snapshot orq-golden/);
    assert.match(args[1]!, /-no-snapshot-load -no-snapshot-save$/);
    assert.match(result.deviceId, /^emulator-\d+$/);
    await host.teardown();
  });

  it("an own machine's -gpu host snapshot boots on the probed X display; when the renderer fails or the display goes, cold in software", async () => {
    const h = await harness({ cacheGpu: "host", probeLines: ["nvidia=595.99.02", "nvidia_dev=1", "x_display=:0"] }, { provider: "byo", purpose: "machine" });
    const host = h.make({ kind: "byo" });
    await host.prepare(h.box.connection, signal());
    const bootLease = async (id: string) => {
      h.leases.push(lease(id));
      await host.boot({ leaseId: id, profile, fresh: true }, signal());
    };
    await bootLease("on-gpu");
    assert.match((await h.box.emulatorArgs())[0]!, /-gpu host .*-snapshot orq-golden/);
    assert.deepEqual(await h.box.emulatorDisplays(), ["DISPLAY=:0"]);
    // The renderer does not start (the emulator logs it, QEMU idles unbooted): no wait for the boot timeout.
    await h.box.failRenderer();
    await bootLease("renderer-failed");
    assert.match((await h.box.emulatorArgs())[2]!, /-gpu swangle_indirect .*-no-snapshot-load -no-snapshot-save$/);
    assert.deepEqual((await h.box.emulatorDisplays()).slice(1), ["DISPLAY=:0", "DISPLAY="]);
    // Logged out: no display to render through, so no host attempt at all.
    h.box.probeLines.splice(h.box.probeLines.indexOf("x_display=:0"), 1);
    await host.refreshReadiness();
    await bootLease("logged-out");
    assert.equal((await h.box.emulatorArgs()).length, 4);
    assert.match((await h.box.emulatorArgs())[3]!, /-gpu swangle_indirect .*-no-snapshot-load -no-snapshot-save$/);
    await host.teardown();
  });

  it("reattaches after a daemon restart: the same hub and token, the leased emulator kept, an orphan stopped", async () => {
    const h = await harness();
    const first = h.make();
    await first.prepare(h.box.connection, signal());
    const booted = [];
    for (const id of ["keep", "orphan"]) {
      h.leases.push(lease(id));
      const result = await first.boot({ leaseId: id, profile, fresh: true }, signal());
      h.leases.at(-1)!.deviceId = result.deviceId;
      booted.push(result.deviceId);
    }
    const token = first.hubToken();
    const pid = async (serial: string) => Number(await readFile(join(h.box.root, `emu-${serial.slice(9)}.pid`), "utf8"));
    const [keepPid, orphanPid] = [await pid(booted[0]!), await pid(booted[1]!)];
    await first.dispose();
    // The orphan's lease ended while the daemon was down.
    h.leases.splice(1, 1);
    const second = h.make();
    await second.prepare(h.box.connection, signal());
    assert.equal(second.hubToken(), token, "the running hub was reattached");
    assert.equal(await isProcessAlive(keepPid), true);
    assert.equal(await waitForExit(orphanPid, 5_000), true, "the orphan was stopped");
    assert.equal(second.capacity().used, 1);
    await second.teardown();
    assert.equal(await waitForExit(keepPid, 5_000), true);
  });

  it("a state file that cannot be read (a lost link, or the box refuses it) keeps the running emulators recorded", async () => {
    const h = await harness();
    const first = h.make();
    await first.prepare(h.box.connection, signal());
    h.leases.push(lease("keep"));
    await first.boot({ leaseId: "keep", profile, fresh: true }, signal());
    await first.dispose();
    const readFileOf = h.box.connection.readFile;
    const failures = [disconnectedError(), Object.assign(new Error("too many open files"), { code: "EMFILE" })];
    h.box.connection.readFile = async (path, options) => {
      const failure = path.endsWith("/android-host.json") ? failures.shift() : undefined;
      if (failure) throw failure;
      return readFileOf(path, options);
    };
    const second = h.make();
    await assert.rejects(second.prepare(h.box.connection, signal()), /not connected/);
    await assert.rejects(second.prepare(h.box.connection, signal()), /cannot be read/);
    await second.prepare(h.box.connection, signal());
    assert.equal(second.capacity().used, 1);
    await second.teardown();
  });

  it("an emulator stopped on reattach because no lease holds it is no longer listed and frees its slot", async () => {
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    h.leases.push(lease("ended"));
    const { deviceId } = await host.boot({ leaseId: "ended", profile, fresh: true }, signal());
    const pid = Number(await readFile(join(h.box.root, `emu-${deviceId.slice(9)}.pid`), "utf8"));
    h.leases.length = 0;
    await host.prepare(h.box.connection, signal());
    assert.equal(await waitForExit(pid, 5_000), true);
    assert.equal(host.capacity().used, 0);
    assert.ok(!(await host.listDevices()).some((device) => device.booted));
    await host.teardown();
  });

  it("an emulator that dies by itself is no longer listed and frees its slot; a link lost while it is checked keeps it", async (t) => {
    t.mock.timers.enable({ apis: ["setInterval"] });
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    h.leases.push(lease("held"));
    const { deviceId } = await host.boot({ leaseId: "held", profile, fresh: true }, signal());
    const pid = Number(await readFile(join(h.box.root, `emu-${deviceId.slice(9)}.pid`), "utf8"));
    const exec = h.box.connection.exec;
    let lost = true;
    const sampled = new Promise<void>((resolve) => {
      h.box.connection.exec = (spec) => {
        // A link lost while a program runs reads as its SIGHUP.
        if (lost && spec.args?.[0] === `/proc/${pid}/stat`) return exec({ command: "/bin/sh", args: ["-c", "kill -HUP $$"] });
        if (spec.args?.[0] === "/proc/meminfo") resolve();
        return exec(spec);
      };
    });
    t.mock.timers.tick(15_000);
    await sampled;
    assert.equal(host.capacity().used, 1);
    lost = false;
    process.kill(pid, "SIGKILL");
    assert.equal(await waitForExit(pid, 5_000), true);
    const freed = new Promise<void>((resolve) => host.onChange(() => host.capacity().used === 0 && resolve()));
    t.mock.timers.tick(15_000);
    await freed;
    assert.ok(!(await host.listDevices()).some((device) => device.booted));
    await host.teardown();
  });

  it("an idle machine's agent-device daemon is not started again by a check while it is stopped", async (t) => {
    t.mock.timers.enable({ apis: ["setInterval"] });
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    const { exec, readFile: read } = h.box.connection;
    let stopping = false;
    const looked: string[] = [];
    h.box.connection.exec = (spec) => {
      if (spec.args?.includes("daemon") && spec.args.includes("stop")) {
        stopping = true;
        t.mock.timers.tick(30_000);
      }
      return exec(spec);
    };
    h.box.connection.readFile = async (path, options) => {
      if (stopping && path.endsWith("/daemon.json")) looked.push(path);
      return read(path, options);
    };
    await host.stopHelpers();
    assert.equal(stopping, true);
    assert.deepEqual(looked, []);
    assert.equal(host.agentDeviceConfigPath(), null);
    await host.teardown();
  });

  it("a link lost before an emulator no lease holds is stopped leaves it to the next prepare", async () => {
    const h = await harness();
    const first = h.make();
    await first.prepare(h.box.connection, signal());
    h.leases.push(lease("ended"));
    const { deviceId } = await first.boot({ leaseId: "ended", profile, fresh: true }, signal());
    const pid = Number(await readFile(join(h.box.root, `emu-${deviceId.slice(9)}.pid`), "utf8"));
    await first.dispose();
    h.leases.length = 0;
    const writeFileOf = h.box.connection.writeFile;
    h.box.connection.writeFile = async (path, data, options) => {
      await writeFileOf(path, data, options);
      if (!path.endsWith("/android-host.json")) return;
      h.box.connection.writeFile = writeFileOf;
      h.box.connection.setConnected(false);
    };
    const second = h.make();
    await assert.rejects(second.prepare(h.box.connection, signal()));
    h.box.connection.setConnected(true);
    await second.prepare(h.box.connection, signal());
    assert.equal(await waitForExit(pid, 5_000), true);
    assert.equal(second.capacity().used, 0);
    await second.teardown();
  });

  it("the device tools' checks read working while they install", async () => {
    const h = await harness();
    const host = h.make();
    await host.prepare(h.box.connection, signal());
    await writeFile(join(h.box.root, "tools", "node_modules", "agent-device", "package.json"), JSON.stringify({ name: "agent-device", version: "0.0.0" }));
    const cancel = new AbortController();
    let working: string[] = [];
    const prepared = host.prepare(h.box.connection, cancel.signal, (progress) => {
      if (progress.step !== "tools" || progress.state !== "running") return;
      working = host.readiness().checks.flatMap((check) => (check.state === "working" ? [check.id] : []));
      cancel.abort();
    });
    await assert.rejects(prepared);
    assert.deepEqual(working.sort(), ["tool:agent-device", "tool:expo-device-hub"]);
    await host.teardown();
  });

  it("torn down while it prepares, ends the prepare and leaves no helper running", async () => {
    const h = await harness();
    const host = h.make();
    let teardown: Promise<void> | null = null;
    const preparing = host.prepare(h.box.connection, signal(), (progress) => {
      if (progress.step === "hub" && progress.state === "done") teardown ??= host.teardown();
    });
    await assert.rejects(preparing, { code: "CANCELLED" });
    await teardown;
    assert.deepEqual([host.hubOrigin(), host.agentDeviceConfigPath()], [null, null]);
    await assert.rejects(host.prepare(h.box.connection, signal()), /no longer a device host/);
  });

  it("fails at once without KVM (the box record's report or the probe), naming the reason", async () => {
    const reported = await harness({}, { kvm: false });
    const host = reported.make();
    await assert.rejects(host.prepare(reported.box.connection, signal()), /cannot run Android emulators: it has no usable \/dev\/kvm/);
    assert.equal(host.state().status, "failed");
    await host.dispose();
    const probed = await harness({ kvm: "missing" }, { kvm: undefined });
    const other = probed.make();
    await assert.rejects(other.prepare(probed.box.connection, signal()), /no usable \/dev\/kvm/);
    await other.dispose();
  });

  it("needs ffmpeg: without sudo it asks the owner to install it", async () => {
    const h = await harness({ ffmpeg: "missing" });
    const host = h.make();
    await assert.rejects(host.prepare(h.box.connection, signal()), /needs ffmpeg with libx264/);
    assert.equal(host.state().status, "needs-setup");
    await host.dispose();
  });

  it("an own machine's capacity comes from its probe (CPUs, memory, disk), not a fixed setting; refuses boots while tearing down", async () => {
    const GiB = 1024 ** 3;
    const h = await harness({ cpus: 32, diskFreeBytes: 12 * GiB }, { provider: "byo", purpose: "machine" });
    h.settings.android.maxLocalDevices = 3;
    const host = h.make({ kind: "byo" });
    await host.prepare(h.box.connection, signal());
    // 32 CPUs and 64 GiB would run 16; 12 GiB of disk (4 kept free, 2 per emulator) runs 4.
    const capacity = host.capacity();
    assert.equal(capacity.total, 4);
    assert.equal(capacity.basis?.cpus, 32);
    assert.equal(capacity.basis?.freeDiskBytes, 12 * GiB);
    assert.equal(capacity.basis?.accel, "kvm");
    assert.equal(host.cacheState(), "unknown");
    const teardown = host.teardown();
    await assert.rejects(host.boot({ leaseId: "late", profile, fresh: true }, signal()), /being turned off/);
    await teardown;
  });
});

describe("the device cache's AVDs in a box", { concurrency: false }, () => {

  it("an older cache's untuned AVD (no markers), another config or another emulator is not trusted", async () => {
    const legacy = await createFakeLinuxBox({ cacheAvds: "legacy" });
    const tuned = await createFakeLinuxBox();
    cleanups.push(legacy.cleanup, tuned.cleanup);
    const avdHome = (box: FakeLinuxBox) => join(box.root, "avd");
    assert.equal(await boxAvdState(LOCAL_EXECUTOR, avdHome(legacy), profile), "outdated");
    assert.equal(await boxGolden(LOCAL_EXECUTOR, avdHome(legacy), profile, "outdated", "37.2.12"), null);
    assert.equal(await boxAvdState(LOCAL_EXECUTOR, avdHome(tuned), profile), "cache");
    assert.deepEqual(await boxGolden(LOCAL_EXECUTOR, avdHome(tuned), profile, "cache", "37.2.12"), { snapshot: "orq-golden", gpu: "swiftshader_indirect", source: "cache" });
    assert.equal(await boxGolden(LOCAL_EXECUTOR, avdHome(tuned), profile, "cache", "38.0.0"), null, "another emulator build");
    const marker = join(avdHome(tuned), "orq-pixel-9.avd", "orq-avd.json");
    await writeFile(marker, JSON.stringify({ ...JSON.parse(await readFile(marker, "utf8")), configHash: "0000000000000000" }));
    assert.equal(await boxAvdState(LOCAL_EXECUTOR, avdHome(tuned), profile), "outdated");
  });
});

describe("androidRentalSpec", () => {
  it("takes the Linux hosts' own time limit (pool.androidLifetimeMinutes), not the Mac hosts'", () => {
    const settings: DevicesSettings = structuredClone(DEFAULT_DEVICES_SETTINGS);
    settings.ios.lifetimeMinutes = 600;
    settings.pool.androidLifetimeMinutes = 90;
    const spec = androidRentalSpec(settings);
    assert.equal(spec.lifetimeMinutes, 90);
    assert.equal(spec.size, "16vcpu");
    settings.pool.provider = "hetzner";
    settings.pool.androidSize = "ccx33";
    assert.deepEqual(androidRentalSpec(settings, [{ id: "ccx33", label: "CCX33", vcpu: 8, ramGb: 32, diskGb: 240, gpu: null, hourlyUsd: 0.2, regions: [] }]), {
      provider: "hetzner",
      size: "ccx33",
      sizeLabel: "CCX33",
      image: null,
      hourlyUsd: 0.2,
      lifetimeMinutes: 90
    });
  });
});
