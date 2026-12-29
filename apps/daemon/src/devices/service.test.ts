import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { DEVICES_ACTION_EVENT, DEVICES_LEASE_CLOSED_EVENT, DEVICES_LEASE_EVENT, type DeviceLeaseEventPayload } from "@orquester/api";

import { DeviceError } from "./errors.ts";
import { DeviceScreenshots } from "./screenshots.ts";
import { DeviceService } from "./service.ts";
import { DeviceLeaseStore, DeviceSettingsStore } from "./store.ts";
import { FakeActionExecutor, FakeDeviceHost, FakeHostFactory, FakeMachineAccess, startTestDeviceService } from "./testing.ts";

const ANDROID_ON = { android: { enabled: true } };
const signal = () => new AbortController().signal;
const codeOf = async (promise: Promise<unknown>): Promise<string | null> => {
  try {
    await promise;
    return null;
  } catch (error) {
    return error instanceof DeviceError ? error.code : `unexpected: ${String(error)}`;
  }
};

test("open → ready lease on the local host; list, release and the events they publish", async () => {
  const host = new FakeDeviceHost();
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    const opened = await t.service.toolOpen("t1", { platform: "android", profile: "pixel-fold" }, signal());
    assert.equal(opened.ready, true);
    assert.equal(opened.lease.state, "ready");
    assert.equal(opened.lease.key, "local/dev-1");
    assert.equal(opened.lease.name, "Pixel Fold");
    assert.equal(opened.lease.controller, "agent");
    assert.equal(host.booted[0]!.profile.id, "pixel-fold");
    const states = t.events.filter((event) => event.type === DEVICES_LEASE_EVENT).map((event) => (event.payload as DeviceLeaseEventPayload).lease.state);
    assert.deepEqual(states.slice(0, 1), ["starting"]);
    assert.equal(states.at(-1), "ready");
    // Persisted.
    await t.service.flush();
    const stored = JSON.parse(await readFile(join(t.dir, "device-leases.json"), "utf8"));
    assert.equal(stored.leases[0].state, "ready");

    const list = t.service.toolList("t2");
    assert.deepEqual(list.mine, []);
    assert.deepEqual(list.busy.map((entry) => entry.key), ["local/dev-1"]);
    assert.deepEqual(list.platforms.map((entry) => [entry.platform, entry.enabled, entry.ready]), [
      ["ios", false, false],
      ["android", true, true]
    ]);
    assert.ok(list.profiles.every((profile) => profile.platform === "android"));

    const closed = await t.service.toolClose("t1", { device: "local/dev-1", shutdown: true });
    assert.equal(closed.lease.state, "released");
    assert.deepEqual(host.released.map((entry) => entry.shutdown), [true]);
    assert.ok(t.events.some((event) => event.type === DEVICES_LEASE_CLOSED_EVENT && (event.payload as { leaseId: string }).leaseId === opened.lease.id));
    assert.deepEqual(t.service.leaseSummaries(), []);
  } finally {
    await t.cleanup();
  }
});

test("agents see and open only the profiles Settings → Devices offers (as the panel's picker)", async () => {
  const host = new FakeDeviceHost();
  const t = await startTestDeviceService({
    factories: [new FakeHostFactory("local", ["android"], [host])],
    settings: { android: { enabled: true, profiles: ["pixel-tablet", "pixel-fold"] } }
  });
  try {
    assert.deepEqual(
      t.service.toolList("t1").profiles.map((profile) => profile.id),
      ["pixel-tablet", "pixel-fold"]
    );
    // A disabled profile is refused with the enabled ones and how the owner enables more.
    const refused = await t.service.toolOpen("t1", { platform: "android", profile: "galaxy-s26" }, signal()).then(
      () => null,
      (error: unknown) => error
    );
    assert.ok(refused instanceof DeviceError && refused.code === "INVALID_ARGUMENT");
    for (const offered of ["pixel-tablet", "pixel-fold"]) assert.ok(refused.message.includes(offered));
    assert.equal(host.booted.length, 0);
    // None named: the default (Pixel 9) is off, so the first enabled one.
    const opened = await t.service.toolOpen("t1", { platform: "android" }, signal());
    assert.equal(host.booted[0]!.profile.id, "pixel-tablet");
    assert.equal(opened.lease.name, "Pixel Tablet");
  } finally {
    await t.cleanup();
  }
});

test("limits: the chat's lease cap, a full host, a platform that is off or not set up", async () => {
  const host = new FakeDeviceHost();
  host.total = 2;
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: { ...ANDROID_ON, maxLeasesPerChat: 1, pool: { capacityWaitSeconds: 0 } } });
  try {
    await t.service.toolOpen("t1", { platform: "android" }, signal());
    assert.equal(await codeOf(t.service.toolOpen("t1", { platform: "android" }, signal())), "DEVICE_LEASE_LIMIT");
    await t.service.toolOpen("t2", { platform: "android" }, signal());
    assert.equal(await codeOf(t.service.toolOpen("t3", { platform: "android" }, signal())), "DEVICE_CAPACITY");
    assert.equal(await codeOf(t.service.toolOpen("t3", { platform: "ios" }, signal())), "PLATFORM_NOT_READY");
    assert.equal(await codeOf(t.service.toolOpen("t3", { platform: "android", profile: "iphone-17-pro" }, signal())), "INVALID_ARGUMENT");
  } finally {
    await t.cleanup();
  }

  const broken = new FakeDeviceHost();
  broken.status = { status: "needs-setup", detail: "KVM missing" };
  broken.checks = [{ id: "kvm", label: "Hardware virtualization", state: "missing", detail: null }];
  const u = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [broken])], settings: ANDROID_ON });
  try {
    await assert.rejects(u.service.toolOpen("t1", { platform: "android" }, signal()), (error: DeviceError) => error.code === "PLATFORM_NOT_READY" && /Hardware virtualization/.test(error.message));
  } finally {
    await u.cleanup();
  }
});

test("a host the daemon can fix itself is set up first (the setup job is published), then the lease boots", async () => {
  const host = new FakeDeviceHost();
  host.status = { status: "needs-setup", detail: null };
  host.checks = [{ id: "android-sdk", label: "Android SDK", state: "missing", detail: null, fixActionId: "install-android-sdk" }];
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    const opened = await t.service.toolOpen("t1", { platform: "android" }, signal());
    assert.equal(opened.lease.state, "ready");
    assert.deepEqual(host.ensured, [["install-android-sdk"]]);
    const job = t.service.setupJob("android");
    assert.equal(job?.state, "done");
    assert.equal(job?.percent, 100);
  } finally {
    await t.cleanup();
  }
});

test("open_device answers starting after its wait while boot and launch continue", async (context) => {
  const host = new FakeDeviceHost();
  let finish!: () => void;
  const gate = new Promise<void>((resolve) => (finish = resolve));
  const original = host.bootImpl;
  host.bootImpl = async (request, abort) => {
    await gate;
    return original(request, abort);
  };
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    context.mock.timers.enable({ apis: ["setTimeout"] });
    const started = t.nextEvent((type, payload) => type === DEVICES_LEASE_EVENT && (payload as DeviceLeaseEventPayload).lease.state === "starting");
    const opening = t.service.toolOpen("t1", { platform: "android", app: "com.example" }, signal());
    await started;
    await new Promise((resolve) => setImmediate(resolve));
    // The documented open_device wait is nine minutes; the external host boot remains blocked.
    context.mock.timers.tick(9 * 60_000);
    const opened = await opening;
    assert.equal(opened.ready, false);
    assert.equal(opened.lease.state, "starting");
    assert.ok(opened.progress!.includes("Pixel 9"));
    await assert.rejects(t.service.toolAction("t1", undefined, { action: "snapshot" }, signal()), (error: DeviceError) => error.code === "UNAVAILABLE" && /list_devices/.test(error.message));
    const ready = t.nextEvent((type, payload) => type === DEVICES_LEASE_EVENT && (payload as DeviceLeaseEventPayload).lease.state === "ready");
    finish();
    await ready;
    // The boot carried on, and the app is launched once the device is ready.
    assert.deepEqual(t.actions.launches, ["com.example"]);
  } finally {
    finish();
    await t.cleanup();
  }
});

test("a boot that fails reads as its failure, not as a release", async () => {
  const host = new FakeDeviceHost();
  host.bootImpl = async () => {
    throw new DeviceError("UNAVAILABLE", "Preparing Pixel 9 for first use failed.");
  };
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    await assert.rejects(t.service.toolOpen("t1", { platform: "android" }, signal()), (error: DeviceError) => error.code === "UNAVAILABLE" && /first use failed/.test(error.message));
    assert.deepEqual(t.service.leaseSummaries({ threadId: "t1" }), []);
  } finally {
    await t.cleanup();
  }
});

test("controller handoff and actions: the user's input takes control, agent input is refused, reads still run", async () => {
  const host = new FakeDeviceHost();
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    const { lease } = await t.service.toolOpen("t1", { platform: "android" }, signal());
    const tapped = await t.service.toolAction("t1", undefined, { action: "tap", x: 10, y: 20 }, signal());
    assert.equal(tapped.entry.actor, "agent");
    assert.ok(t.events.some((event) => event.type === DEVICES_ACTION_EVENT));
    assert.equal(await codeOf(t.service.toolAction("t1", undefined, { action: "tap" }, signal())), "INVALID_ARGUMENT");

    t.service.userInput("local", lease.stream!.deviceParam);
    assert.equal(t.service.lease(lease.id)?.controller, "user");
    const beforeDenied = t.actions.calls.length;
    assert.equal(await codeOf(t.service.toolAction("t1", lease.key!, { action: "tap", ref: "@e1" }, signal())), "DEVICE_CONTROLLED_BY_USER");
    assert.equal(t.actions.calls.length, beforeDenied, "refused input must never reach a device executor");
    assert.equal(await codeOf(t.service.toolAction("t1", lease.key!, { action: "snapshot" }, signal())), null);
    t.service.setController(lease.id, "agent");
    assert.equal(await codeOf(t.service.toolAction("t1", lease.key!, { action: "tap", ref: "@e1" }, signal())), null);
    assert.deepEqual(t.service.actions(lease.id).map((entry) => entry.kind), ["tap", "snapshot", "tap"]);
    // Another chat cannot reach it.
    assert.equal(await codeOf(t.service.toolAction("t2", lease.key!, { action: "snapshot" }, signal())), "DEVICE_NOT_LEASED");
  } finally {
    await t.cleanup();
  }
});

test("screenshots are kept per lease (deviceRef), served back, and dropped when the chat closes", async () => {
  const host = new FakeDeviceHost();
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [host])], settings: ANDROID_ON });
  try {
    t.actions.result = () => ({ log: { summary: "Took a screenshot" }, image: { mimeType: "image/png", data: Buffer.from("png-bytes"), width: 1, height: 1 } });
    const { lease } = await t.service.toolOpen("t1", { platform: "android" }, signal());
    const shot = await t.service.toolAction("t1", undefined, { action: "screenshot" }, signal());
    assert.ok(shot.screenshotId);
    assert.equal(shot.image?.base64, Buffer.from("png-bytes").toString("base64"));
    assert.deepEqual((await t.service.screenshot(lease.id, shot.screenshotId!))?.data, Buffer.from("png-bytes"));
    assert.equal(await t.service.screenshot(lease.id, "../../etc"), null);
    let latest = shot;
    for (let i = 0; i < 20; i += 1) latest = await t.service.toolAction("t1", undefined, { action: "screenshot" }, signal());
    assert.equal(await t.service.screenshot(lease.id, shot.screenshotId!), null, "only the most recent twenty screenshots survive");
    await t.service.toolClose("t1", {});
    assert.deepEqual((await t.service.screenshot(lease.id, latest.screenshotId!))?.data, Buffer.from("png-bytes"), "chat thumbnails outlive their released lease");
    await t.service.releaseThread("t1");
    assert.deepEqual(t.service.leaseSummaries(), []);
    assert.equal(await t.service.screenshot(lease.id, latest.screenshotId!), null);
  } finally {
    await t.cleanup();
  }
});

test("a screenshot still being taken or written when its chat closes is not kept", async () => {
  const image = { mimeType: "image/png" as const, data: Buffer.from("png-bytes") };
  let open = true;
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("local", ["android"], [new FakeDeviceHost()])], settings: ANDROID_ON, deps: { threadExists: () => open } });
  try {
    const shots = new DeviceScreenshots(join(t.dir, "shots"));
    const saved = shots.save("t1", "lease", image);
    await shots.forgetThread("t1");
    assert.equal(await shots.read("lease", (await saved)!), null);

    t.actions.result = () => {
      open = false;
      return { log: { summary: "Took a screenshot" }, image: { ...image, width: 1, height: 1 } };
    };
    await t.service.toolOpen("t1", { platform: "android" }, signal());
    assert.equal((await t.service.toolAction("t1", undefined, { action: "screenshot" }, signal())).screenshotId, undefined);
  } finally {
    await t.cleanup();
  }
});

test("device_install reads only inside the chat's project", async () => {
  const project = await mkdtemp(join(tmpdir(), "orq-devices-project-"));
  await mkdir(join(project, "build"), { recursive: true });
  await writeFile(join(project, "build", "app.apk"), "apk");
  const outside = await mkdtemp(join(tmpdir(), "orq-devices-outside-"));
  await writeFile(join(outside, "outside.apk"), "private");
  await symlink(join(outside, "outside.apk"), join(project, "build", "escape.apk"));
  const host = new FakeDeviceHost();
  const t = await startTestDeviceService({
    factories: [new FakeHostFactory("local", ["android"], [host])],
    settings: ANDROID_ON,
    deps: { threadProject: () => project }
  });
  try {
    await t.service.toolOpen("t1", { platform: "android" }, signal());
    const installed = await t.service.toolInstall("t1", { path: join(project, "build", "app.apk") }, signal());
    assert.equal(installed.appId, "com.example.app");
    assert.deepEqual(t.actions.installs, [join(project, "build", "app.apk")]);
    for (const path of [join(outside, "outside.apk"), join(project, "build", "escape.apk")]) {
      await assert.rejects(t.service.toolInstall("t1", { path }, signal()), (error: DeviceError) => error.code === "INVALID_ARGUMENT" && /inside this chat's project/.test(error.message));
    }
    assert.equal(t.actions.installs.length, 1, "rejected paths must not reach the executor");
    assert.equal(await codeOf(t.service.toolInstall("t1", { path: join(project, "missing.apk") }, signal())), "INVALID_ARGUMENT");
  } finally {
    await t.cleanup();
    await rm(project, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("an action or install that ends after its lease was released answers with the lease as it was, and keeps no log", async () => {
  const project = await mkdtemp(join(tmpdir(), "orq-devices-project-"));
  await writeFile(join(project, "app.apk"), "apk");
  let release = (): void => undefined;
  const t = await startTestDeviceService({
    factories: [new FakeHostFactory("local", ["android"], [new FakeDeviceHost()])],
    settings: ANDROID_ON,
    deps: {
      threadProject: () => {
        release();
        return project;
      }
    }
  });
  const openThenReleaseMidCall = async () => {
    release = () => undefined;
    const { lease } = await t.service.toolOpen("t1", { platform: "android" }, signal());
    release = () => void t.service.releaseLease(lease.id, "user");
    return lease;
  };
  try {
    t.actions.result = () => {
      release();
      return { log: { summary: "Took a snapshot" } };
    };
    const acted = await openThenReleaseMidCall();
    const result = await t.service.toolAction("t1", undefined, { action: "snapshot" }, signal());
    assert.equal(t.service.lease(acted.id), undefined);
    assert.deepEqual([result.lease.id, result.lease.key, result.entry.summary], [acted.id, acted.key, "Took a snapshot"]);
    assert.deepEqual(t.service.actions(acted.id), []);

    const installing = await openThenReleaseMidCall();
    const installed = await t.service.toolInstall("t1", { path: join(project, "app.apk") }, signal());
    assert.equal(t.service.lease(installing.id), undefined);
    assert.deepEqual([installed.lease.id, installed.appId], [installing.id, "com.example.app"]);
    assert.deepEqual(t.service.actions(installing.id), []);
  } finally {
    await t.cleanup();
    await rm(project, { recursive: true, force: true });
  }
});

test("the toolset switch, the idle sweep, and a host going away", async () => {
  const host = new FakeDeviceHost();
  const factory = new FakeHostFactory("local", ["android"], [host]);
  let now = Date.parse("2026-10-27T10:00:00.000Z");
  const t = await startTestDeviceService({ factories: [factory], settings: ANDROID_ON, deps: { now: () => now } });
  try {
    assert.equal(t.service.toolsAvailable(), true);
    const tools: string[] = [];
    t.service.events.on("tools", () => tools.push("changed"));
    await t.service.updateSettings({ agents: { enabled: false } });
    assert.equal(t.service.toolsAvailable(), false);
    assert.deepEqual(tools, ["changed"]);
    assert.equal(await codeOf(t.service.toolOpen("t1", { platform: "android" }, signal())), "DEVICES_DISABLED");
    await t.service.updateSettings({ agents: { enabled: true } });

    const a = await t.service.toolOpen("t1", { platform: "android" }, signal());
    const b = await t.service.toolOpen("t2", { platform: "android" }, signal());
    now += 30 * 60_000;
    t.service.viewerActive(b.lease.id);
    now += 40 * 60_000;
    await t.service.sweepIdle();
    assert.deepEqual(t.service.leaseSummaries().map((lease) => lease.id), [b.lease.id]);
    assert.notEqual(a.lease.id, b.lease.id);

    // The host goes: its leases are lost, and the agent hears DEVICE_LOST.
    factory.ctx!.removeHost("local");
    assert.equal(t.service.lease(b.lease.id)?.state, "lost");
    await assert.rejects(t.service.toolAction("t2", undefined, { action: "snapshot" }, signal()), (error: DeviceError) => error.code === "DEVICE_LOST" && /open_device/.test(error.message));
    assert.equal(await codeOf(t.service.toolAction("t2", b.lease.id, { action: "snapshot" }, signal())), "DEVICE_LOST");
  } finally {
    await t.cleanup();
  }
});

test("a host that goes away while a device boots: the boot is aborted, its lease stays lost and a device that came up anyway is handed back", async () => {
  const host = new FakeDeviceHost();
  const factory = new FakeHostFactory("local", ["android"], [host]);
  const booted = { deviceId: "late", name: "Pixel 9", osVersion: "Android 15", stream: { kind: "serve-emu" as const, deviceParam: "late" } };
  host.bootImpl = (_request, abort) => new Promise((resolve) => abort.addEventListener("abort", () => resolve(booted)));
  const t = await startTestDeviceService({ factories: [factory], settings: ANDROID_ON });
  try {
    for (const finish of ["boots", "fails"]) {
      const { lease, done } = await t.service.beginOpen({ threadId: "t1", platform: "android", openedBy: "user", rentalApproved: true }, signal());
      // The boot in flight ends once the service aborts it.
      const refused = assert.rejects(done, (error: DeviceError) => error.code === "DEVICE_LOST" && /Its host is gone/.test(error.message), finish);
      factory.ctx!.removeHost("local");
      await refused;
      assert.equal(t.service.lease(lease.id)?.state, "lost");
      assert.deepEqual(host.released.map((entry) => entry.lease.deviceId), ["late"]);
      host.bootImpl = (_request, abort) => new Promise((_resolve, reject) => abort.addEventListener("abort", () => reject(new Error("aborted"))));
      factory.ctx!.addHost(host);
    }
  } finally {
    await t.cleanup();
  }
});

test("start: a lease whose boot a restart interrupted is lost; releasing it reaches the host; one of a closed chat is released, and the screenshots of closed chats go", async () => {
  const dir = await mkdtemp(join(tmpdir(), "orq-devices-restart-"));
  const base = { hostId: "local", platform: "android", profile: "pixel-9", name: "Pixel 9", osVersion: "Android 15", controller: "agent", openedBy: "agent", createdAt: "2026-10-27T10:00:00.000Z", lastUsedAt: "2026-10-27T10:00:00.000Z" };
  await writeFile(
    join(dir, "device-leases.json"),
    JSON.stringify({
      version: 1,
      leases: [
        { ...base, id: "s", threadId: "open", deviceId: null, state: "starting" },
        { ...base, id: "r", threadId: "open", deviceId: "emulator-1", state: "ready" },
        { ...base, id: "c", threadId: "closed", deviceId: "emulator-2", state: "ready" }
      ]
    })
  );
  const host = new FakeDeviceHost();
  await mkdir(join(dir, "shots", "c"), { recursive: true });
  await writeFile(join(dir, "shots", "c", "thread"), "closed");
  await writeFile(join(dir, "shots", "c", "shot.png"), "png-bytes");
  // Chats whose leases all ended earlier: one still open, one gone.
  for (const [lease, thread] of [["kept", "open"], ["orphan", "closed"]] as const) {
    await mkdir(join(dir, "shots", lease));
    await writeFile(join(dir, "shots", lease, "thread"), thread);
    await writeFile(join(dir, "shots", lease, "shot.png"), "png-bytes");
  }
  const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };
  const service = new DeviceService({
    settingsStore: new DeviceSettingsStore({ file: join(dir, "devices.json"), logger: quiet }),
    leaseStore: new DeviceLeaseStore({ file: join(dir, "device-leases.json"), logger: quiet }),
    factories: [new FakeHostFactory("local", ["android"], [host])],
    actions: new FakeActionExecutor(),
    screenshots: new DeviceScreenshots(join(dir, "shots"), quiet),
    publish: () => undefined,
    threadExists: (id) => id !== "closed",
    logger: quiet,
    idleTimer: false
  });
  try {
    await service.start();
    assert.deepEqual(
      service.leaseSummaries().map((lease) => [lease.id, lease.state]),
      [
        ["s", "lost"],
        ["r", "ready"]
      ]
    );
    assert.deepEqual(host.released.map((entry) => entry.lease.id), ["c"]);
    for (const lease of ["c", "orphan"]) assert.equal(await service.screenshot(lease, "shot"), null, lease);
    assert.ok(await service.screenshot("kept", "shot"));
    // Its device id was never stored: the host still hands back what the interrupted boot left.
    await service.releaseLease("s", "user");
    assert.deepEqual(host.released.map((entry) => entry.lease.id), ["c", "s"]);
  } finally {
    await service.stop();
    await rm(dir, { recursive: true, force: true });
  }
});

test("a host whose link drops suspends its ready leases; they resume when it is ready again", async () => {
  const host = new FakeDeviceHost("box:mac1", "box", ["ios"], "Mac host");
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("box", ["ios"], [host])], settings: { ios: { enabled: true } } });
  try {
    const opened = await t.service.toolOpen("t1", { platform: "ios" }, signal());
    assert.equal(opened.lease.state, "ready");
    host.status = { status: "unreachable", detail: "Reconnecting to the host…" };
    host.changed();
    assert.equal(t.service.lease(opened.lease.id)?.state, "suspended");
    assert.equal(await codeOf(t.service.toolAction("t1", undefined, { action: "snapshot" }, signal())), "UNAVAILABLE");
    host.status = { status: "ready", detail: null };
    host.changed();
    assert.equal(t.service.lease(opened.lease.id)?.state, "ready");
  } finally {
    await t.cleanup();
  }
});

test("a lease waiting for a starting host sits through its progress lines and goes on when it is ready", async () => {
  const host = new FakeDeviceHost("box:mac1", "box", ["ios"], "Mac host");
  host.status = { status: "starting", detail: "Preparing: installing the device tools…" };
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("box", ["ios"], [host])], settings: { ios: { enabled: true } } });
  try {
    const opening = t.service.beginOpen({ threadId: "t1", platform: "ios", openedBy: "user", rentalApproved: true }, signal()).then((opened) => opened.done);
    // More progress lines than placement has rounds: none of them is a new status.
    for (let i = 0; i < 10; i += 1) {
      await new Promise((resolve) => setImmediate(resolve));
      host.status = { status: "starting", detail: `Preparing: step ${i}` };
      host.changed();
    }
    host.status = { status: "ready", detail: null };
    host.changed();
    const lease = await opening;
    assert.equal(lease.state, "ready");
    assert.equal(lease.hostId, "box:mac1");
  } finally {
    await t.cleanup();
  }
});

test("a Mac rental is promised only while one can be rented: a provider that quotes, and placement that may rent", async () => {
  const factory = new FakeHostFactory("box", ["ios"], [], () => new FakeDeviceHost("box:m1", "box", ["ios"], "Mac host"));
  const t = await startTestDeviceService({ factories: [factory], settings: { ios: { enabled: true } } });
  const ios = () => t.service.toolList("t1").platforms.find((entry) => entry.platform === "ios")!;
  try {
    assert.equal(ios().ready, false);
    assert.match(ios().detail ?? "", /can be rented/);
    assert.doesNotMatch(ios().detail ?? "", /rents one/);
    assert.deepEqual(t.service.snapshot().pool?.rentable, []);

    factory.quote = { platform: "ios", provider: "blacksmith", providerLabel: "Blacksmith", size: "6vcpu", sizeLabel: "6 vCPU macOS", hourlyUsd: 4.8, lifetimeMinutes: 240, needsApproval: true };
    assert.match(ios().detail ?? "", /rents one/);
    assert.deepEqual(t.service.snapshot().pool?.rentable, ["ios"]);

    await t.service.updateSettings({ pool: { placement: "local-only" } });
    assert.doesNotMatch(ios().detail ?? "", /rents one/);
    assert.deepEqual(t.service.snapshot().pool?.rentable, []);
  } finally {
    await t.cleanup();
  }
});

const NOTICE = "Research — real iOS in a VM";
function researchHost(): FakeDeviceHost {
  const host = new FakeDeviceHost("vphone:b1", "byo", ["ios"], "Studio Mac");
  host.researchNotice = NOTICE;
  return host;
}

test("a research host neither makes its platform ready nor takes a setup that did not name it", async () => {
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("byo", ["ios"], [researchHost()])], settings: { ios: { enabled: true } } });
  try {
    assert.equal(t.service.toolList("t1").platforms.find((entry) => entry.platform === "ios")?.ready, false);
    assert.throws(() => t.service.startSetup("ios"), (error: DeviceError) => error.code === "PLATFORM_NOT_READY");
  } finally {
    await t.cleanup();
  }
});

test("a setup names its host: the research host runs its own fix, and an unknown host is refused", async () => {
  const mac = new FakeDeviceHost("box:m1", "box", ["ios"], "Mac host");
  const research = researchHost();
  research.status = { status: "needs-setup", detail: null };
  research.checks = [{ id: "template", label: "Template", state: "missing", detail: null, fixActionId: "vphone-template" }];
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("box", ["ios"], [mac]), new FakeHostFactory("byo", ["ios"], [research])], settings: { ios: { enabled: true } } });
  try {
    assert.throws(() => t.service.startSetup("ios", undefined, "vphone:nope"), (error: DeviceError) => error.code === "HOST_NOT_FOUND");
    const job = t.service.startSetup("ios", ["vphone-template"], "vphone:b1");
    assert.equal(job.hostId, "vphone:b1");
    assert.deepEqual(research.ensured, [["vphone-template"]]);
    assert.deepEqual(mac.ensured, []);
  } finally {
    await t.cleanup();
  }
});

test("an agent names a host to open on: any visible host of the platform; a research host only once ready", async () => {
  const mac = new FakeDeviceHost("box:m1", "box", ["ios"], "Mac host");
  const research = researchHost();
  research.status = { status: "needs-setup", detail: null };
  research.checks = [{ id: "template", label: "Template", state: "missing", detail: null, fixActionId: "vphone-template" }];
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("box", ["ios"], [mac]), new FakeHostFactory("byo", ["ios"], [research])], settings: { ios: { enabled: true } } });
  try {
    const onMac = await t.service.toolOpen("t1", { platform: "ios", hostId: "box:m1" }, signal());
    assert.equal(onMac.lease.hostId, "box:m1");
    assert.equal(onMac.notice, undefined);
    assert.equal(await codeOf(t.service.toolOpen("t1", { platform: "android", hostId: "box:m1" }, signal())), "INVALID_ARGUMENT");
    await t.service.toolClose("t1", { device: onMac.lease.id });
    assert.equal(await codeOf(t.service.toolOpen("t1", { platform: "ios", hostId: "vphone:b1" }, signal())), "PLATFORM_NOT_READY");
    assert.deepEqual(research.ensured, [], "an agent's open never starts the template build");

    research.status = { status: "ready", detail: null };
    research.checks = [];
    research.changed();
    const opened = await t.service.toolOpen("t1", { platform: "ios", hostId: "vphone:b1" }, signal());
    assert.equal(opened.lease.hostId, "vphone:b1");
    assert.equal(opened.notice, NOTICE);
  } finally {
    await t.cleanup();
  }
});

test("a research host's long setup leaves the platform's own setup alone", async () => {
  const mac = new FakeDeviceHost("box:m1", "box", ["ios"], "Mac host");
  mac.status = { status: "needs-setup", detail: null };
  mac.checks = [{ id: "simctl", label: "Simulators", state: "missing", detail: null, fixActionId: "install-simulators" }];
  const research = researchHost();
  research.status = { status: "needs-setup", detail: null };
  research.checks = [{ id: "template", label: "Template", state: "missing", detail: null, fixActionId: "vphone-template" }];
  let finishTemplate: () => void = () => undefined;
  research.ensureImpl = () => new Promise<void>((resolve) => (finishTemplate = resolve));
  const t = await startTestDeviceService({ factories: [new FakeHostFactory("box", ["ios"], [mac]), new FakeHostFactory("byo", ["ios"], [research])], settings: { ios: { enabled: true } } });
  try {
    assert.equal(t.service.startSetup("ios", ["vphone-template"], "vphone:b1").state, "running");
    assert.equal(t.service.startSetup("ios").hostId, "box:m1");
    assert.equal(t.service.startSetup("ios", ["vphone-template"], "vphone:b1").hostId, "vphone:b1", "asked again, it joins its own job");
    assert.deepEqual(research.ensured, [["vphone-template"]]);
  } finally {
    finishTemplate();
    await t.cleanup();
  }
});

test("a rental the pool's caps would refuse is not promised", async () => {
  const factory = new FakeHostFactory("box", ["ios"], [], () => new FakeDeviceHost("box:m1", "box", ["ios"], "Mac host"));
  factory.quote = { platform: "ios", provider: "blacksmith", providerLabel: "Blacksmith", size: "6vcpu", sizeLabel: "6 vCPU macOS", hourlyUsd: 4.8, lifetimeMinutes: 240, needsApproval: true };
  const t = await startTestDeviceService({ factories: [factory], settings: { ios: { enabled: true } } });
  try {
    assert.deepEqual(t.service.snapshot().pool?.rentable, ["ios"]);
    await t.service.updateSettings({ pool: { maxHourlyUsd: 1 } });
    assert.deepEqual(t.service.snapshot().pool?.rentable, []);
  } finally {
    await t.cleanup();
  }
});

test("a Hidden machine's host is never listed, placed on or opened by id; once visible, it is preferred over a rental", async () => {
  const access = new FakeMachineAccess();
  access.set("jasper", { machineId: "ts:jasper-node", visibility: "hidden" });
  const jasper = new FakeDeviceHost("box:jasper", "byo", ["android"], "jasper (your Linux machine)");
  jasper.boxInfo = { boxId: "jasper", provider: "byo", hourlyUsd: 0, startedAt: "2026-11-22T00:00:00.000Z", deadlineAt: null };
  const rented = new FakeDeviceHost("box:rented", "box", ["android"], "Android host (Blacksmith, 16 vCPU)");
  rented.boxInfo = { boxId: "rented", provider: "blacksmith", hourlyUsd: 1.92, startedAt: "2026-11-22T00:00:00.000Z", deadlineAt: null };
  const t = await startTestDeviceService({
    factories: [new FakeHostFactory("box", ["android"], [jasper, rented])],
    settings: { ...ANDROID_ON, pool: { placement: "pool-only" } },
    deps: { machineAccess: access }
  });
  try {
    assert.deepEqual(t.service.toolList("t1").hosts.map((host) => host.id), ["box:rented"]);
    // Named, it answers exactly like an id that names no host.
    const hidden = await t.service.toolOpen("t1", { platform: "android", hostId: "box:jasper" }, signal()).catch((error: DeviceError) => error);
    const unknown = await t.service.toolOpen("t1", { platform: "android", hostId: "box:nothing" }, signal()).catch((error: DeviceError) => error);
    assert.ok(hidden instanceof DeviceError && unknown instanceof DeviceError);
    assert.equal(hidden.code, "HOST_NOT_FOUND");
    assert.equal(hidden.message.replace("box:jasper", "<id>"), unknown.message.replace("box:nothing", "<id>"));
    const placed = await t.service.toolOpen("t1", { platform: "android" }, signal());
    assert.equal(placed.lease.hostId, "box:rented");
    assert.equal(jasper.booted.length, 0);

    access.set("jasper", { machineId: "ts:jasper-node", visibility: "free" });
    access.changed();
    const summary = t.service.toolList("t2").hosts.find((host) => host.id === "box:jasper");
    assert.equal(summary?.machineId, "ts:jasper-node");
    const own = await t.service.toolOpen("t2", { platform: "android" }, signal());
    assert.equal(own.lease.hostId, "box:jasper");
    const named = await t.service.toolOpen("t3", { platform: "android", hostId: "box:jasper" }, signal());
    assert.equal(named.lease.hostId, "box:jasper");

    // "Device simulators" off behaves like Hidden for devices.
    access.set("jasper", { machineId: "ts:jasper-node", visibility: "free", capabilities: { devices: false, commands: true, chats: true } });
    access.changed();
    assert.equal(await codeOf(t.service.toolOpen("t4", { platform: "android", hostId: "box:jasper" }, signal())), "HOST_NOT_FOUND");
  } finally {
    await t.cleanup();
  }
});
