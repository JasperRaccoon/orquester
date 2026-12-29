import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import test, { type TestContext } from "node:test";
import { setImmediate as turn } from "node:timers/promises";

import { type DeviceExecutor, LOCAL_EXECUTOR } from "./executor.ts";
import { HUB_LAUNCHER, type HubDeps, hubArgs, HubSupervisor, shouldRecycle } from "./hub.ts";

test("hub: Android streaming uses loopback and requires authentication", () => {
  const args = hubArgs(41234);
  for (const [flag, value] of [["--platform", "android"], ["--host", "127.0.0.1"], ["--port", "41234"]]) assert.equal(args[args.indexOf(flag!) + 1], value);
  for (const flag of ["--require-token", "--hide-sidebar", "--hide-boot-device"]) assert.ok(args.includes(flag), flag);
});

test("hub: with the proxy's counts, recycle shortly after the last stream closed, never while one is open", () => {
  const now = 1_000_000;
  const base = { captureChildren: 2, connections: 3, openViewers: 0, lastViewerLeftAt: now - 15_000, lastViewerAt: now - 20_000, idleSince: null, now };
  assert.equal(shouldRecycle(base), true, "pooled HTTP connections do not count once the proxy reports");
  assert.equal(shouldRecycle({ ...base, openViewers: 1 }), false);
  assert.equal(shouldRecycle({ ...base, lastViewerLeftAt: now - 1_000 }), false, "grace for a reconnect");
  assert.equal(shouldRecycle({ ...base, lastViewerLeftAt: null }), false, "never watched since the hub started");
  assert.equal(shouldRecycle({ ...base, captureChildren: 0 }), false);
});

test("hub: without counts, recycle capture sessions only after a full idle minute with no viewer", () => {
  const now = 1_000_000;
  const base = { captureChildren: 2, connections: 0, openViewers: null, lastViewerLeftAt: null, lastViewerAt: null, idleSince: now - 60_000, now };
  assert.equal(shouldRecycle(base), true);
  assert.equal(shouldRecycle({ ...base, captureChildren: 0 }), false, "nothing to recycle");
  assert.equal(shouldRecycle({ ...base, connections: 1 }), false, "a viewer is connected");
  assert.equal(shouldRecycle({ ...base, idleSince: now - 1_000 }), false, "not idle long enough");
  assert.equal(shouldRecycle({ ...base, idleSince: null }), false);
  assert.equal(shouldRecycle({ ...base, lastViewerAt: now - 5_000 }), false, "the service saw a viewer");
});

function hubDeps(executor: DeviceExecutor, extra: Partial<HubDeps> = {}): HubDeps {
  return {
    nodePath: "node",
    cli: () => "cli.mjs",
    env: {},
    hubStateDir: "/state",
    logPath: "/logs/hub.log",
    marker: { key: "ORQ_HUB_TEST", value: "yes" },
    persist: async () => undefined,
    onChange: () => undefined,
    logger: { info: () => undefined, warn: () => undefined, error: () => undefined },
    executor,
    ...extra
  };
}

/** A machine whose hubs answer at once and die on a signal; while `unreachable`, its processes cannot be read. */
async function hubMachine(t: TestContext) {
  const server = createServer((_req, res) => res.end("ok"));
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  const machine = { unreachable: false, dropsAfterSpawn: false, spawnUnanswered: false, stateUnreadable: false, spawned: 0, running: new Set<number>() };
  const read = () => {
    if (machine.unreachable) throw new Error("reading the box failed: no answer");
  };
  const executor: DeviceExecutor = {
    ...LOCAL_EXECUTOR,
    where: "box:fake",
    async spawnDetached() {
      const pid = 1000 + ++machine.spawned;
      machine.running.add(pid);
      machine.unreachable = machine.dropsAfterSpawn;
      if (machine.spawnUnanswered) throw new Error("node did not start in the box: no answer");
      return pid;
    },
    list: async (path) => (path === "/state" && machine.spawned > 0 ? ["server-20001.json"] : []),
    remove: async () => undefined,
    async readText(path) {
      if (machine.stateUnreadable) throw new Error("reading the box failed: no answer");
      if (path !== "/state/server-20001.json") return null;
      return JSON.stringify({ pid: 1000 + machine.spawned, token: "hub-token" });
    },
    async procStat(pid) {
      read();
      return machine.running.has(pid) ? { pid, comm: "node", state: "S", ppid: 1, pgrp: pid, cpuTicks: 0, startTicks: 1 } : null;
    },
    environ: async () => new Map([["ORQ_HUB_TEST", "yes"]]),
    cmdline: async () => ["node", HUB_LAUNCHER],
    procStats: async () => [],
    tcpRows: async () => [],
    async signal(_pgid, pid) {
      read();
      return machine.running.delete(pid);
    },
    pickFreePort: async () => 20_001
  };
  const endpoint = async () => ({ origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, close: async () => undefined });
  const hub = new HubSupervisor(hubDeps(executor, { endpoint }));
  t.after(() => hub.detach());
  return { machine, hub };
}

test("hub: a check the machine did not answer keeps the running hub", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { machine, hub } = await hubMachine(t);
  await hub.start();
  machine.unreachable = true;
  t.mock.timers.tick(5_000);
  await assert.rejects(hub.start(), /no answer/); // in turn: the check is over
  assert.equal(hub.status(), "running");
  machine.unreachable = false;
  await hub.start();
  assert.deepEqual([...machine.running], [1001]);
});

test("hub: a hub whose start could not be followed is stopped before another one starts", async (t) => {
  const { machine, hub } = await hubMachine(t);
  machine.dropsAfterSpawn = true;
  await assert.rejects(hub.start(), /no answer/);
  assert.equal(hub.status(), "failed");
  machine.dropsAfterSpawn = machine.unreachable = false;
  await hub.start();
  assert.equal(hub.status(), "running");
  assert.deepEqual([...machine.running], [1002]);
});

test("hub: a hub that started without telling its pid is stopped before another one starts", async (t) => {
  const { machine, hub } = await hubMachine(t);
  machine.spawnUnanswered = true;
  await assert.rejects(hub.start(), /did not start/);
  assert.deepEqual([...machine.running], [1001]);
  machine.spawnUnanswered = false;
  await hub.start();
  assert.deepEqual([...machine.running], [1002]);
});

test("hub: a machine lost while the hub's token is read fails the reattach, and a later one keeps the hub", async (t) => {
  const { machine, hub } = await hubMachine(t);
  await hub.start();
  const record = hub.current()!;
  await hub.forget();
  machine.stateUnreadable = true;
  await assert.rejects(hub.attach(record), /no answer/);
  machine.stateUnreadable = false;
  assert.equal(await hub.attach(record), true);
  assert.deepEqual([...machine.running], [1001]);
});

test("hub: a recorded hub that no longer answers is stopped before another one starts", async (t) => {
  const { machine, hub } = await hubMachine(t);
  await hub.start();
  await hub.forget();
  const silent = { pid: 1001, port: 20_002, startedAt: "2026-01-01T00:00:00.000Z" };
  assert.equal(await hub.attach(silent), false);
  await hub.start();
  assert.deepEqual([...machine.running], [1002]);
});

test("hub: a stop the machine did not answer ends as stopped, and the next start stops that hub first", async (t) => {
  const { machine, hub } = await hubMachine(t);
  await hub.start();
  machine.unreachable = true;
  await assert.rejects(hub.stop(), /no answer/);
  assert.equal(hub.status(), "stopped");
  machine.unreachable = false;
  await hub.start();
  assert.deepEqual([...machine.running], [1002]);
});

test("hub: each failed restart doubles the delay once, up to a minute", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 0 });
  const tries: number[] = [];
  const hub = new HubSupervisor(hubDeps(LOCAL_EXECUTOR, { cli: () => (tries.push(Date.now() / 1000), null) }));
  t.after(() => hub.detach());
  await assert.rejects(hub.start(), /not installed/);
  for (let second = 0; second < 130; second++) {
    t.mock.timers.tick(1_000);
    await turn();
  }
  assert.deepEqual(tries, [0, 5, 7, 11, 19, 35, 67, 127]);
});
