import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, it, type TestContext } from "node:test";

import { DEFAULT_DEVICES_SETTINGS, type DevicesSettings } from "@orquester/api";
import type { StoredBox, StoredDeviceLease } from "@orquester/config";

import type { BoxConnection } from "../../boxes/contracts.ts";
import type { CreateDeviceHostBoxRequest, DeviceHostPreparer } from "../../boxes/service/index.ts";
import type { DaemonBoxes } from "../../boxes/wiring.ts";
import { isDeviceError } from "../errors.ts";
import type { DeviceHost, DeviceHostFactory, DeviceHostFactoryContext, DeviceHostProgress } from "../host.ts";
import { FakeMachineAccess } from "../testing.ts";
import type { DeviceToolchain } from "../toolchain/index.ts";
import { createBoxHostFactory, deviceHostOfRecord } from "./box-host.ts";
import { FakeMacBox } from "./box/testing.ts";

const quiet = { info: () => undefined, warn: () => undefined, error: () => undefined };
const T0 = Date.parse("2026-10-27T10:00:00.000Z");

function record(id: string, overrides: Partial<StoredBox> = {}): StoredBox {
  return {
    id,
    purpose: "device-host",
    kind: "macos",
    provider: "blacksmith",
    region: "blacksmith",
    size: "6vcpu",
    sizeLabel: "6 vCPU M4 · 24 GB",
    name: `orq-${id}`,
    os: "darwin",
    hourlyUsd: 4.8,
    createdAt: new Date(T0).toISOString(),
    readyAt: new Date(T0).toISOString(),
    deadlineAt: new Date(T0 + 4 * 3_600_000).toISOString(),
    state: "ready",
    ...overrides
  } as StoredBox;
}

/** The parts of the box wiring the factory uses, over in-memory records and fake Macs. */
class FakeBoxes {
  readonly records = new Map<string, StoredBox>();
  readonly macs = new Map<string, FakeMacBox>();
  private readonly connections = new Map<string, BoxConnection>();
  private readonly registryEvents = new EventEmitter();
  private readonly hubEvents = new EventEmitter();
  preparer: DeviceHostPreparer | null = null;
  readonly started: CreateDeviceHostBoxRequest[] = [];
  readonly destroyed: { boxId: string; reason: string; message?: string }[] = [];
  enabled = true;
  configured = true;

  mac(boxId: string, mac = new FakeMacBox({ toolsInstalled: true })): FakeMacBox {
    this.macs.set(boxId, mac);
    this.connections.set(boxId, mac.connection());
    return mac;
  }

  set(next: StoredBox): void {
    this.records.set(next.id, next);
    this.registryEvents.emit("change", next.id);
  }

  setConnected(boxId: string, connected: boolean): void {
    this.macs.get(boxId)!.setConnected(connected);
    this.hubEvents.emit("change", boxId, connected);
  }

  get fetch(): typeof fetch {
    return async (input, init) => {
      const port = Number(new URL(String(input instanceof Request ? input.url : input)).port);
      const mac = [...this.macs.values()].find((candidate) => candidate.forwards.includes(port));
      if (!mac) throw new TypeError("fetch failed");
      return mac.fetch(input, init);
    };
  }

  wiring(): Pick<DaemonBoxes, "service" | "registry" | "hub"> {
    const boxes = this;
    return {
      service: {
        enabled: () => boxes.enabled,
        settings: {
          adapter: (id: string) => {
            if (id !== "blacksmith") throw new Error("no such provider");
            return { id, label: "Blacksmith" };
          },
          configured: () => boxes.configured,
          offers: async () => ({ sizes: [] })
        },
        setDeviceHostPreparer: (preparer: DeviceHostPreparer | null) => {
          boxes.preparer = preparer;
        },
        async startDeviceHostBox(request: CreateDeviceHostBoxRequest) {
          boxes.started.push(request);
          const id = `new${boxes.started.length}`;
          boxes.set(
            record(id, {
              state: "provisioning",
              readyAt: null,
              setup: [{ id: "create", label: "Create", state: "running", startedAt: null, finishedAt: null, message: null }]
            })
          );
          return { id };
        },
        async destroyBox(boxId: string, reason: string, message?: string) {
          boxes.destroyed.push({ boxId, reason, ...(message ? { message } : {}) });
          boxes.set({ ...boxes.records.get(boxId)!, state: "destroyed" });
          return {};
        }
      },
      registry: {
        list: () => [...boxes.records.values()],
        get: (boxId: string) => boxes.records.get(boxId),
        onChange: (listener: (boxId: string) => void) => {
          boxes.registryEvents.on("change", listener);
          return () => void boxes.registryEvents.off("change", listener);
        }
      },
      hub: {
        get: (boxId: string) => boxes.connections.get(boxId),
        onConnectionChange: (listener: (boxId: string, connected: boolean) => void) => {
          boxes.hubEvents.on("change", listener);
          return () => void boxes.hubEvents.off("change", listener);
        }
      }
    } as unknown as Pick<DaemonBoxes, "service" | "registry" | "hub">;
  }
}

describe("box device host factory", () => {
  let appDir: string;
  let boxes: FakeBoxes;
  let settings: DevicesSettings;
  let leases: StoredDeviceLease[];
  let added: Map<string, DeviceHost>;
  let factory: DeviceHostFactory;
  let hostChanges: EventEmitter;

  const eventually = (predicate: () => boolean, what: string): Promise<void> => new Promise((resolve, reject) => {
    const check = () => { if (predicate()) finish(); };
    const finish = (error?: Error) => {
      clearTimeout(timer);
      hostChanges.off("change", check);
      if (error) reject(error); else resolve();
    };
    const timer = setTimeout(() => finish(new Error(`timed out waiting for ${what}`)), 5_000);
    hostChanges.on("change", check);
    check();
  });

  const context = (): DeviceHostFactoryContext => ({
    settings: () => settings,
    activeLeases: (hostId) => leases.filter((lease) => lease.hostId === hostId),
    addHost: (host) => {
      added.set(host.id, host);
      host.onChange(() => hostChanges.emit("change"));
      hostChanges.emit("change");
    },
    removeHost: (hostId) => { added.delete(hostId); hostChanges.emit("change"); }
  });

  const make = () =>
    createBoxHostFactory({
      appDir,
      boxes: () => boxes.wiring(),
      toolchain: { toolBin: () => process.execPath } as unknown as DeviceToolchain,
      logger: quiet,
      fetch: boxes.fetch
    });

  beforeEach(async (t) => {
    (t as TestContext).mock.timers.enable({ apis: ["Date", "setInterval"], now: T0 + 60_000 });
    appDir = await mkdtemp(join(tmpdir(), "orq-box-factory-"));
    boxes = new FakeBoxes();
    settings = { ...DEFAULT_DEVICES_SETTINGS, ios: { ...DEFAULT_DEVICES_SETTINGS.ios, enabled: true } };
    leases = [];
    added = new Map();
    hostChanges = new EventEmitter();
    factory = make();
  });

  afterEach(async () => {
    await factory.stop();
    await rm(appDir, { recursive: true, force: true });
  });

  it("knows which boxes are device hosts", () => {
    assert.deepEqual(deviceHostOfRecord(record("a")), { kind: "box", platform: "ios" });
    assert.equal(deviceHostOfRecord(record("a", { state: "destroyed" })), null);
    assert.equal(deviceHostOfRecord(record("a", { purpose: "temporary" })), null);
    assert.deepEqual(deviceHostOfRecord(record("b", { provider: "byo", purpose: "machine", deviceHost: true })), { kind: "byo", platform: "ios" });
    assert.equal(deviceHostOfRecord(record("b", { provider: "byo", purpose: "machine", deviceHost: false })), null);
    // Linux: rented device hosts run Android; an own Linux machine only with a usable /dev/kvm.
    assert.deepEqual(deviceHostOfRecord(record("c", { provider: "byo", purpose: "machine", deviceHost: true, os: "linux", kind: "linux", kvm: true })), { kind: "byo", platform: "android" });
    assert.equal(deviceHostOfRecord(record("c", { provider: "byo", purpose: "machine", deviceHost: true, os: "linux", kind: "linux", kvm: false })), null);
    assert.equal(deviceHostOfRecord(record("c", { provider: "byo", purpose: "machine", deviceHost: true, os: "linux", kind: "linux" })), null);
    assert.deepEqual(deviceHostOfRecord(record("d", { kind: "linux" })), { kind: "box", platform: "android" });
    assert.equal(deviceHostOfRecord(record("d", { kind: "windows" })), null);
    // An own Windows machine runs Android (WHPX is its probe's to check), paired as one or reported win32.
    assert.deepEqual(deviceHostOfRecord(record("e", { provider: "byo", purpose: "machine", deviceHost: true, kind: "windows", os: null })), { kind: "byo", platform: "android" });
    assert.deepEqual(deviceHostOfRecord(record("e", { provider: "byo", purpose: "machine", deviceHost: true, kind: "linux", os: "win32" })), { kind: "byo", platform: "android" });
    assert.equal(deviceHostOfRecord(record("e", { provider: "byo", purpose: "machine", deviceHost: false, kind: "windows", os: "win32" })), null);
  });

  it("an own Windows machine is one Android host, streamed through the daemon (no direct gate)", async () => {
    settings = { ...settings, android: { ...settings.android, enabled: true } };
    boxes.records.set("w", record("w", { provider: "byo", purpose: "machine", deviceHost: true, kind: "windows", os: "win32", machineName: "minipc" }));
    await factory.start(context());
    assert.deepEqual([...added.keys()], ["box:w"]);
    const host = added.get("box:w")!;
    assert.deepEqual({ kind: host.kind, platforms: host.platforms, label: host.label }, { kind: "byo", platforms: ["android"], label: "minipc (your Windows machine)" });
    assert.equal(host.directStream, undefined);
    // Never connected: offline, with the fix.
    assert.equal(host.state().status, "unreachable");
    assert.deepEqual(host.problems?.().map((problem) => problem.code), ["machine-asleep"]);
    boxes.set({ ...boxes.records.get("w")!, deviceHost: false });
    assert.deepEqual([...added.keys()], []);
  });

  it("adopts rented device hosts and own Macs at start, and follows their boxes", async () => {
    boxes.records.set("a", record("a"));
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true, machineName: "Studio" }));
    boxes.records.set("d", record("d", { state: "destroyed" }));
    boxes.records.set("e", record("e", { purpose: "temporary" }));
    boxes.mac("a");
    boxes.mac("b");
    await factory.start(context());

    assert.deepEqual([...added.keys()].sort(), ["box:a", "box:b"]);
    assert.equal(added.get("box:a")!.kind, "box");
    assert.equal(added.get("box:b")!.kind, "byo");
    await eventually(() => added.get("box:a")!.state().status === "ready" && added.get("box:b")!.state().status === "ready", "both hosts ready");
    assert.ok(boxes.preparer, "the devices setup step is the factory's");
    assert.equal(added.get("box:a")!.box?.()?.hourlyUsd, 4.8);
    assert.equal(added.get("box:b")!.box?.()?.hourlyUsd, 0);

    // The link drops: unreachable (the service suspends its leases); back: ready again.
    boxes.setConnected("a", false);
    assert.equal(added.get("box:a")!.state().status, "unreachable");
    boxes.setConnected("a", true);
    await eventually(() => added.get("box:a")!.state().status === "ready", "reattached");

    // The box goes: its host goes (the service marks its leases lost).
    boxes.set({ ...boxes.records.get("a")!, state: "destroyed" });
    assert.ok(!added.has("box:a"));
    // The owner unticks "Use for device simulators".
    boxes.set({ ...boxes.records.get("b")!, deviceHost: false });
    assert.ok(!added.has("box:b"));

    await factory.stop();
    assert.equal(boxes.preparer, null);
  });

  it("stopping the device service while a rented host is set up does not fail its setup", async () => {
    boxes.records.set("a", record("a", { state: "provisioning" }));
    boxes.mac("a");
    await factory.start(context());
    const lines: string[] = [];
    let stopped: Promise<void> | null = null;
    await boxes.preparer!({
      boxId: "a",
      connection: boxes.wiring().hub.get("a")!,
      signal: new AbortController().signal,
      log: (line) => {
        lines.push(line);
        stopped ??= factory.stop();
      }
    });
    await stopped;
    assert.match(lines.at(-1)!, /was stopped while it was being prepared/);
  });

  it("follows the machines registry: a Hidden machine or one with Device simulators off is no device host, whatever the box's own flag", async () => {
    const access = new FakeMachineAccess();
    access.set("b", { visibility: "hidden" });
    access.set("c", { visibility: "free" });
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true }));
    boxes.records.set("c", record("c", { provider: "byo", purpose: "machine", deviceHost: false }));
    boxes.mac("b");
    boxes.mac("c");
    factory = createBoxHostFactory({ appDir, boxes: () => boxes.wiring(), toolchain: { toolBin: () => process.execPath } as unknown as DeviceToolchain, logger: quiet, fetch: boxes.fetch, machineAccess: access });
    await factory.start(context());
    assert.deepEqual([...added.keys()], ["box:c"]);

    access.set("b", { visibility: "ask" });
    access.set("c", { visibility: "free", capabilities: { devices: false, commands: true, chats: true } });
    access.changed();
    assert.deepEqual([...added.keys()], ["box:b"]);
  });

  it("an Apple Silicon Mac is an iOS host and an Android host that share it; an Intel Mac runs iOS only", async () => {
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true, machineName: "Studio", arch: "arm64" }));
    boxes.records.set("c", record("c", { provider: "byo", purpose: "machine", deviceHost: true, machineName: "Old", arch: "x64" }));
    boxes.mac("b");
    boxes.mac("c");
    await factory.start(context());
    assert.deepEqual([...added.keys()].sort(), ["box:b", "box:b:android", "box:c"]);
    const android = added.get("box:b:android")!;
    assert.deepEqual({ kind: android.kind, platforms: android.platforms, box: android.box?.()?.boxId }, { kind: "byo", platforms: ["android"], box: "b" });

    const ios = added.get("box:b")!;
    const intel = added.get("box:c")!;
    // Ready, with the Macs' RAM read (24 GB: three stock simulators).
    await eventually(() => [ios, intel].every((host) => host.state().status === "ready" && host.capacity().total === 3), "both Macs' iOS hosts ready");
    // Two emulators leased on the same Mac: their memory comes off the simulators' room.
    leases = [{ id: "A1", hostId: "box:b:android" } as StoredDeviceLease, { id: "A2", hostId: "box:b:android" } as StoredDeviceLease];
    assert.equal(ios.capacity().total, 1);
    assert.equal(intel.capacity().total, 3);

    // Android is off in Settings → Devices: the Mac never starts preparing it (no SDK download); turned on, it does.
    assert.equal(android.state().status, "disabled");
    const probes = () => boxes.macs.get("b")!.log.filter((line) => line === "sh probe").length;
    boxes.setConnected("b", false);
    boxes.setConnected("b", true);
    assert.equal(probes(), 0);
    settings = { ...settings, android: { ...settings.android, enabled: true } };
    factory.settingsChanged?.(settings);
    await eventually(() => probes() > 0 && android.state().status !== "starting", "the Mac's Android host prepared");

    // Device simulators off for the Mac: both of its hosts go.
    boxes.set({ ...boxes.records.get("b")!, deviceHost: false });
    assert.deepEqual([...added.keys()], ["box:c"]);
  });

  it("quotes a rental from Settings → Devices and the month's spending", async () => {
    await factory.start(context());
    const { providerLabel: _iosProviderLabel, sizeLabel: _iosSizeLabel, ...iosQuote } = factory.provisionQuote!("ios")!;
    assert.deepEqual(iosQuote, {
      platform: "ios",
      provider: "blacksmith",
      size: "6vcpu",
      hourlyUsd: 4.8,
      lifetimeMinutes: 240,
      needsApproval: true
    });
    settings = { ...settings, pool: { ...settings.pool, rentWithoutAsking: true, monthlyCapUsd: 100 } };
    assert.equal(factory.provisionQuote!("ios")!.needsApproval, false);
    // A device host that ran 17 h this month ($81.6) leaves no room for 4 h more ($19.2) under $100.
    boxes.records.set("old", record("old", { state: "destroyed", providerRef: { runId: 1 }, createdAt: new Date(T0 - 17 * 3_600_000).toISOString(), destroyedAt: new Date(T0).toISOString() }));
    assert.equal(factory.provisionQuote!("ios")!.needsApproval, true);
    // Android: a Blacksmith Linux runner of `pool.androidSize` (default 16 vCPU).
    const { providerLabel: _androidProviderLabel, sizeLabel: _androidSizeLabel, ...androidQuote } = factory.provisionQuote!("android")!;
    assert.deepEqual(androidQuote, {
      platform: "android",
      provider: "blacksmith",
      size: "16vcpu",
      hourlyUsd: 1.92,
      lifetimeMinutes: 240,
      needsApproval: false
    });
    // Each platform's hosts keep their own time limit.
    settings = { ...settings, ios: { ...settings.ios, lifetimeMinutes: 120 }, pool: { ...settings.pool, androidLifetimeMinutes: 60 } };
    assert.equal(factory.provisionQuote!("ios")!.lifetimeMinutes, 120);
    assert.equal(factory.provisionQuote!("android")!.lifetimeMinutes, 60);
    boxes.configured = false;
    assert.equal(factory.provisionQuote!("ios"), null);
  });

  it("counts what running Macs are committed to until their deadline against the monthly cap", async () => {
    settings = { ...settings, pool: { ...settings.pool, rentWithoutAsking: true, monthlyCapUsd: 40 } };
    await factory.start(context());
    assert.equal(factory.provisionQuote!("ios")!.needsApproval, false);
    // A live Mac with 4 h left at $4.80/h: $19.20 committed (plus the new one's $19.20 > $30).
    boxes.records.set("live", record("live", { createdAt: new Date(Date.now()).toISOString(), deadlineAt: new Date(Date.now() + 4 * 3_600_000).toISOString() }));
    settings = { ...settings, pool: { ...settings.pool, monthlyCapUsd: 30 } };
    assert.equal(factory.provisionQuote!("ios")!.needsApproval, true);
    // And `provision` re-checks it while holding the rental slot.
    await assert.rejects(factory.provision!({ platform: "ios", approved: false }, new AbortController().signal), /approval/);
    assert.equal(boxes.started.length, 0);
  });

  it("one caller cancelling stops only its own wait: the shared rental goes on for the others", async () => {
    await factory.start(context());
    const first = new AbortController();
    const cancelled = factory.provision!({ platform: "ios", approved: true }, first.signal);
    let cancellation: unknown;
    void cancelled.catch((error: unknown) => { cancellation = error; });
    const joined = factory.provision!({ platform: "ios", approved: true }, new AbortController().signal);
    await eventually(() => added.has("box:new1"), "the renting host");
    first.abort();
    await new Promise((resolve) => setImmediate(resolve));
    assert.ok(isDeviceError(cancellation) && cancellation.code === "CANCELLED", "cancellation settles after the abort event");
    await assert.rejects(cancelled, (error) => isDeviceError(error) && error.code === "CANCELLED");
    boxes.mac("new1", new FakeMacBox());
    await boxes.preparer!({ boxId: "new1", connection: boxes.wiring().hub.get("new1")!, signal: new AbortController().signal, log: () => undefined });
    boxes.set({ ...boxes.records.get("new1")!, state: "ready", setup: [] });
    assert.equal((await joined).id, "box:new1");
    assert.equal(boxes.started.length, 1);
  });

  it("a failed rented host with no lease goes at once; idle rented hosts are left to the pool (whatever their state)", async (t) => {
    boxes.records.set("a", record("a"));
    boxes.records.set("f", record("f"));
    boxes.mac("f", new FakeMacBox({ nodeVersion: "v20.1.0" }));
    await factory.start(context());
    await eventually(() => added.get("box:f")!.state().status === "failed", "f failed readiness");
    // `a` never connects (unreachable): the pool's idle teardown handles it, not this sweep.
    assert.equal(added.get("box:a")!.state().status, "unreachable");
    t.mock.timers.tick(60_000);
    await eventually(() => boxes.destroyed.length === 1, "the failed host destroyed");
    assert.deepEqual(boxes.destroyed.map((entry) => entry.boxId), ["f"]);
    assert.match(boxes.destroyed[0]!.message ?? "", /Node\.js 22 or newer/);
    t.mock.timers.setTime(Date.now() + 25 * 60_000);
    t.mock.timers.tick(60_000);
    t.mock.timers.setTime(Date.now() + 25 * 60_000);
    t.mock.timers.tick(60_000);
    assert.deepEqual(boxes.destroyed.map((entry) => entry.boxId), ["f"]);
  });

  it("rents a Mac host: refuses without approval, then rents, prepares and resolves it ready", async () => {
    await factory.start(context());
    const refused = factory.provision!({ platform: "ios", approved: false }, new AbortController().signal);
    void refused.catch(() => undefined);
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(boxes.started.length, 0, "an unapproved request cannot start a rental");
    await assert.rejects(refused, (error) => isDeviceError(error) && error.code === "PLATFORM_NOT_READY" && /approval/.test(error.message));

    const progress: DeviceHostProgress[] = [];
    const pending = factory.provision!({ platform: "ios", approved: true, onProgress: (entry) => progress.push(entry) }, new AbortController().signal);
    await eventually(() => added.has("box:new1"), "the renting host");
    assert.deepEqual(boxes.started.map(({ purposeNote: _note, ...request }) => request), [{ kind: "macos", provider: "blacksmith", size: "6vcpu", image: "macos-26", lifetimeMinutes: 240 }]);
    const host = added.get("box:new1")!;
    assert.equal(host.state().status, "starting");

    // The box service connects it and runs its `devices` step (the factory's preparer), then marks it ready.
    const mac = boxes.mac("new1", new FakeMacBox());
    boxes.set({ ...boxes.records.get("new1")!, setup: [{ id: "devices", label: "Prepare", state: "running", startedAt: null, finishedAt: null, message: null }] });
    await boxes.preparer!({ boxId: "new1", connection: boxes.wiring().hub.get("new1")!, signal: new AbortController().signal, log: () => undefined });
    assert.ok(mac.log.includes("install-tools"));
    boxes.set({ ...boxes.records.get("new1")!, state: "ready", setup: [] });

    assert.equal((await pending).id, host.id);
    assert.equal(boxes.started.length, 1);
    assert.equal(host.state().status, "ready");
    assert.ok(progress.some((entry) => entry.step === "rent-host"));
    assert.ok(progress.some((entry) => entry.step === "prepare-host"));
  });

  it("fails a rental whose box is torn down", async () => {
    await factory.start(context());
    const pending = factory.provision!({ platform: "ios", approved: true }, new AbortController().signal);
    await eventually(() => added.has("box:new1"), "the renting host");
    boxes.set({ ...boxes.records.get("new1")!, state: "destroyed", stateReason: "Setup failed; the box was torn down." });
    await assert.rejects(pending, /Setup failed; the box was torn down/);
  });

  it("never destroys an idle rented host (the pool does); an own Mac's helpers stop after pool.idleTeardownMinutes", async (t) => {
    settings = { ...settings, ios: { ...settings.ios, idleTeardownMinutes: 60 }, pool: { ...settings.pool, idleTeardownMinutes: 20 } };
    boxes.records.set("a", record("a"));
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true }));
    const ownMac = boxes.mac("b");
    boxes.mac("a");
    await factory.start(context());
    await eventually(() => added.get("box:a")!.state().status === "ready" && added.get("box:b")!.state().status === "ready", "both hosts ready");

    leases = [{ id: "L1", hostId: "box:b" } as StoredDeviceLease];
    t.mock.timers.tick(60_000);
    t.mock.timers.setTime(Date.now() + 30 * 60_000);
    t.mock.timers.tick(60_000);
    assert.equal(added.get("box:b")!.state().status, "ready", "a host with a lease keeps its helpers");

    leases = [];
    t.mock.timers.tick(60_000);
    t.mock.timers.setTime(Date.now() + 18 * 60_000);
    t.mock.timers.tick(60_000);
    assert.equal(added.get("box:b")!.state().status, "ready");
    t.mock.timers.setTime(Date.now() + 2 * 60_000);
    t.mock.timers.tick(60_000);
    assert.deepEqual(boxes.destroyed, [], "the idle rented host is the pool's");
    assert.ok(added.has("box:a"));
    // The own Mac is never destroyed: its helpers stop.
    await eventually(() => added.get("box:b")!.state().status === "needs-setup", "the idle helpers stopped");
    assert.equal(ownMac.hub, null);
    assert.equal(ownMac.agentRunning, false);
  });

  it("a teardown (the plugin off) stops an own Mac's helpers; a shutdown leaves them running", async () => {
    for (const teardown of [false, true]) {
      factory = make();
      boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true }));
      const ownMac = boxes.mac("b");
      await factory.start(context());
      await eventually(() => added.get("box:b")!.state().status === "ready", "the Mac ready");
      await factory.stop({ teardown });
      assert.deepEqual([ownMac.hub === null, ownMac.agentRunning], [teardown, !teardown]);
    }
  });

  it("devices turned off and quickly on again: the new host prepares after the old one stopped, and keeps its hub and agent-device config", async () => {
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true }));
    const ownMac = boxes.mac("b");
    await factory.start(context());
    await eventually(() => added.get("box:b")!.state().status === "ready", "the Mac ready");

    let release!: () => void;
    ownMac.holdHubSignal = new Promise((resolve) => (release = resolve));
    boxes.set({ ...boxes.records.get("b")!, deviceHost: false });
    boxes.set({ ...boxes.records.get("b")!, deviceHost: true });
    await ownMac.drain();
    assert.equal(ownMac.log.filter((line) => line === "probe").length, 1, "the new host waits");
    release();
    await eventually(() => added.get("box:b")!.state().status === "ready", "the new host ready");
    await ownMac.drain();
    assert.equal(ownMac.hub?.running, true);
    assert.equal(ownMac.agentRunning, true);
    assert.match(await readFile(added.get("box:b")!.agentDeviceConfigPath()!, "utf8"), /daemonAuthToken/);
  });

  it("destroys a rented host on the owner's Destroy and refuses for an own Mac", async () => {
    boxes.records.set("a", record("a"));
    boxes.records.set("b", record("b", { provider: "byo", purpose: "machine", deviceHost: true }));
    boxes.mac("a");
    boxes.mac("b");
    await factory.start(context());
    await added.get("box:a")!.destroy!();
    assert.deepEqual(boxes.destroyed.map(({ boxId, reason }) => ({ boxId, reason })), [{ boxId: "a", reason: "deleted" }]);
    await assert.rejects(added.get("box:b")!.destroy!(), /never destroyed/);
  });
});
