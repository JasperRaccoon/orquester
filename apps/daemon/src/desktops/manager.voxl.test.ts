import { mock, test, type TestContext } from "node:test";
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { createServer, type AddressInfo, type Server } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { DesktopSummary, DesktopVoxlStatus } from "@orquester/api";
import { desktopRuntimeDir, desktopsIndexPath } from "@orquester/config";
import { LocalDesktopHost } from "./desktop-host.ts";
import { DesktopManager, type DesktopManagerOptions, type DesktopTmux } from "./manager.ts";
import { HOST, atomicWrite, noTracker, until } from "./manager-testing.ts";
import { VoxlUnavailableError } from "./voxl-streams.ts";

// The manager's voxl backend against a scripted tmux: the host writes `ready`; the `voxl` window
// plays voxl as voxl-run.sh would run it — its listen line in `voxl.log` for the port it was given,
// whose `/healthz` answers — or a voxl that cannot bind its port, or one that exits. The manager's own
// watches drive everything; no X server, no real voxl.

const VOXL: DesktopVoxlStatus = { available: true, version: "0.3.4", path: "/opt/orquester-tools/voxl/0.3.4/voxl" };
const NO_VOXL: DesktopVoxlStatus = { available: false, version: null, path: null, reason: "voxl is not installed on the server." };

/** Above every pid a system gives out. */
const NO_PID = 0x7fffffff;

/** Every allocated port's `/healthz`: it listens from the allocation on, so no other process can take the port first. */
const healthServers = new Set<Server>();
mock.method(LocalDesktopHost.prototype, "allocatePort", async () => {
  const server = createServer((socket) => {
    socket.once("data", () => socket.end("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok"));
  });
  healthServers.add(server);
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  return (server.address() as AddressInfo).port;
});

type VoxlBehaviour = "listen" | "bind-fails-once" | "exits";

interface Harness {
  manager: DesktopManager;
  appdir: string;
  sessions: string[];
  /** Every `voxl` window's argv. */
  voxlLaunches: string[][];
  /** Pane pid of a listed `voxl` window, the host's beside it; null: none is listed, so nothing here is signalled. */
  voxlPane: number | null;
  /** How many reads of a session's windows succeed before one fails; null: all do. */
  windowReads: number | null;
  behaviour: VoxlBehaviour;
  /** The daemon restarts: another manager finds the desktops still running. */
  restart(): Promise<void>;
}

async function harness(t: TestContext, voxl: DesktopVoxlStatus | (() => Promise<DesktopVoxlStatus>)): Promise<Harness> {
  const appdir = await mkdtemp(join(tmpdir(), "orq-desktop-voxl-"));
  const h: Harness = {
    manager: undefined as unknown as DesktopManager,
    appdir,
    sessions: [],
    voxlLaunches: [],
    voxlPane: null,
    windowReads: null,
    behaviour: "listen",
    restart: async () => {
      await h.manager.shutdown();
      h.manager = new DesktopManager(options);
      await h.manager.load();
      await h.manager.reattach();
    }
  };
  let bindFailed = false;
  const tmux: DesktopTmux = {
    newServiceSession: async (opts) => {
      h.sessions.push(opts.name);
      await atomicWrite(join(opts.cwd, "ready"), "99\n");
    },
    newServiceWindow: async (opts) => {
      if (opts.name !== "voxl") return;
      h.voxlLaunches.push(opts.args);
      const [, dir] = opts.args;
      const port = Number(opts.args.find((arg) => arg.startsWith("--port="))!.slice("--port=".length));
      const log = join(dir!, "voxl.log");
      if (h.behaviour === "bind-fails-once" && !bindFailed) {
        bindFailed = true;
        await writeFile(log, "thread 'main' panicked at src/lib.rs:410:10:\nbind: Os { code: 98, kind: AddrInUse, message: \"Address already in use\" }\n");
        await atomicWrite(join(dir!, "voxl.exit"), "134\n");
        return;
      }
      if (h.behaviour === "exits") {
        await writeFile(log, "[t ERROR voxl] video init failed: X connect: refused\n");
        await atomicWrite(join(dir!, "voxl.exit"), "1\n");
        return;
      }
      await writeFile(log, `[t INFO  voxl] listening on http://127.0.0.1:${port}\n`);
    },
    listServiceSessions: async () => h.sessions,
    listServiceWindows: async () => {
      if (h.windowReads !== null && h.windowReads-- === 0) {
        h.windowReads = null;
        throw new Error("the windows could not be read");
      }
      return h.voxlPane === null ? [] : [{ name: "host", panePid: NO_PID }, { name: "voxl", panePid: h.voxlPane }];
    },
    killServiceSession: async () => {}
  };
  const options: DesktopManagerOptions = {
    baseDir: appdir,
    indexFile: desktopsIndexPath(appdir),
    tmux,
    hostStatus: async () => HOST,
    voxlStatus: typeof voxl === "function" ? voxl : async () => voxl,
    baseEnv: () => ({ PATH: "/usr/bin:/bin" }),
    renderNode: () => false,
    createTracker: (() => noTracker) as unknown as DesktopManagerOptions["createTracker"],
    tmpDir: appdir,
    logger: { warn: () => {}, error: () => {} }
  };
  h.manager = new DesktopManager(options);
  t.after(async () => {
    await h.manager.shutdown();
    for (const server of healthServers) server.close();
    healthServers.clear();
    await rm(appdir, { recursive: true, force: true, maxRetries: 3 });
  });
  await h.manager.load();
  return h;
}

/** A process playing a voxl started before: its window is listed, and its exit is recorded as voxl-run.sh does. */
async function leftVoxl(t: TestContext, h: Harness, desktopId: string): Promise<ChildProcess> {
  const left = spawn("sleep", ["600"], { detached: true, stdio: "ignore" });
  t.after(() => left.kill("SIGKILL"));
  await once(left, "spawn");
  left.once("exit", () => void atomicWrite(join(desktopRuntimeDir(h.appdir, desktopId), "voxl.exit"), "143\n"));
  h.voxlPane = left.pid!;
  return left;
}

test("a new desktop streams with voxl when the host has one, else RFB; a request may name either", async (t) => {
  const withVoxl = await harness(t, VOXL);
  const desktop = await withVoxl.manager.create({ projectPath: withVoxl.appdir, projectRealPath: withVoxl.appdir });
  assert.equal(desktop.video, "voxl");
  assert.deepEqual((await until(withVoxl.manager, desktop.id, (d) => d.voxl?.state !== "starting")).voxl, { state: "ready" });
  const asked = await withVoxl.manager.create({ projectPath: withVoxl.appdir, projectRealPath: withVoxl.appdir, video: "rfb" });
  assert.equal(asked.video, "rfb");
  assert.equal(asked.voxl, undefined);

  const without = await harness(t, NO_VOXL);
  const plain = await without.manager.create({ projectPath: without.appdir, projectRealPath: without.appdir });
  assert.equal(plain.video, "rfb");
  assert.equal(plain.voxl, undefined);
});

test("without a voxl binary a voxl desktop runs on, its stream unavailable with the reason; a viewer is refused", async (t) => {
  const h = await harness(t, NO_VOXL);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  assert.equal(desktop.status, "running");
  const summary = await until(h.manager, desktop.id, (d) => d.voxl?.state === "unavailable");
  assert.match(summary.voxl?.reason ?? "", /not installed/);
  assert.equal(summary.status, "running");
  await assert.rejects(h.manager.voxlUpstream(desktop.id)!(), VoxlUnavailableError);
  assert.equal(h.voxlLaunches.length, 0);
});

test("a viewer arriving while the machine's voxl is still being looked for waits for it instead of being refused", async (t) => {
  let found!: (status: DesktopVoxlStatus) => void;
  const probe = new Promise<DesktopVoxlStatus>((resolve) => (found = resolve));
  const h = await harness(t, () => probe);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  assert.deepEqual(h.manager.get(desktop.id)?.voxl, { state: "starting" });
  const leased = h.manager.voxlUpstream(desktop.id)!();
  found(VOXL);
  const lease = await leased;
  assert.equal(h.voxlLaunches.length, 1);
  assert.ok(h.voxlLaunches[0]!.includes(`--port=${lease.port}`));
  lease.release();
});

test("a viewer's wait for voxl is bounded below the browser's wait for hello", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const h = await harness(t, () => new Promise<DesktopVoxlStatus>(() => {}));
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  const leased = h.manager.voxlUpstream(desktop.id)!();
  t.mock.timers.tick(30_000);
  const outcome = await Promise.race([leased.then(() => "leased", (error: unknown) => error), new Promise((resolve) => setImmediate(() => resolve("waiting")))]);
  assert.ok(outcome instanceof VoxlUnavailableError, String(outcome));
  assert.match(outcome.message, /still being checked/);
});

test("PATCH switches the backend without restarting the desktop; it is persisted", async (t) => {
  const h = await harness(t, VOXL);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "rfb" });
  const toVoxl = await h.manager.update(desktop.id, { video: "voxl" });
  assert.equal(toVoxl.video, "voxl");
  assert.deepEqual((await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready")).voxl, { state: "ready" });
  const toRfb = await h.manager.update(desktop.id, { video: "rfb" });
  assert.equal(toRfb.video, "rfb");
  assert.equal(toRfb.voxl, undefined);
  assert.equal(h.manager.voxlUpstream(desktop.id), null, "an RFB desktop has no voxl relay");
  assert.equal(toRfb.status, "running");
  assert.deepEqual(h.sessions, [`orqsvc-desktop-${desktop.id}`], "the desktop's host was started once");
  await h.manager.flush();
  const index = JSON.parse(await readFile(desktopsIndexPath(h.appdir), "utf8")) as { desktops: Array<{ id: string; video?: unknown }> };
  assert.equal(index.desktops.find((record) => record.id === desktop.id)?.video, "rfb");
});

test("switching to RFB while the machine's voxl is still being looked for stops one left from before", async (t) => {
  const h = await harness(t, () => new Promise<DesktopVoxlStatus>(() => {}));
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  const left = await leftVoxl(t, h, desktop.id);
  await h.manager.update(desktop.id, { video: "rfb" });
  assert.equal(left.signalCode, "SIGTERM");
});

test("switching to RFB stops a voxl left from before a daemon restart whose adoption check failed", async (t) => {
  const h = await harness(t, VOXL);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  const left = await leftVoxl(t, h, desktop.id);
  // The reattach itself reads the session's windows once.
  h.windowReads = 1;
  await h.restart();
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready");
  assert.equal(h.windowReads, null, "the adoption check failed");
  await h.manager.update(desktop.id, { video: "rfb" });
  assert.equal(left.signalCode, "SIGTERM");
});

test("the first viewer starts voxl: loopback port, password only in the 0600 env file; voxl's own exit makes the stream unavailable", async (t) => {
  const h = await harness(t, VOXL);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready");
  assert.equal(h.voxlLaunches.length, 0, "voxl does not run before anyone watches");
  const lease = await h.manager.voxlUpstream(desktop.id)!();
  assert.equal(h.voxlLaunches.length, 1);
  const dir = desktopRuntimeDir(h.appdir, desktop.id);
  const envFile = join(dir, "voxl.env");
  assert.equal((await stat(envFile)).mode & 0o777, 0o600);
  assert.match(await readFile(envFile, "utf8"), new RegExp(`^VOXL_PASSWORD='${lease.password}'$`, "m"));
  assert.ok(!h.voxlLaunches[0]!.join(" ").includes(lease.password), "never in argv");
  assert.ok(h.voxlLaunches[0]!.includes(`--port=${lease.port}`));
  assert.ok(h.voxlLaunches[0]!.includes("--addr=127.0.0.1"));
  assert.ok(!JSON.stringify(h.manager.get(desktop.id)).includes(lease.password), "never in a summary");
  await h.manager.flush();
  assert.ok(!(await readFile(desktopsIndexPath(h.appdir), "utf8")).includes(lease.password), "never in desktops.json");
  // A second viewer shares the running voxl.
  const second = await h.manager.voxlUpstream(desktop.id)!();
  assert.equal(second.port, lease.port);
  assert.equal(h.voxlLaunches.length, 1);

  // voxl exits on its own: the desktop runs on, its viewers fall back to RFB.
  await writeFile(join(dir, "voxl.log"), "[t ERROR voxl] video init failed: X connect: refused\n", { flag: "a" });
  await atomicWrite(join(dir, "voxl.exit"), "1\n");
  const after = await until(h.manager, desktop.id, (d) => d.voxl?.state === "unavailable");
  assert.equal(after.status, "running");
  assert.match(after.voxl?.reason ?? "", /exited \(1\).*X connect: refused/);
  lease.release();
  second.release();
});

test("a taken port is retried once with another", async (t) => {
  const h = await harness(t, VOXL);
  h.behaviour = "bind-fails-once";
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready");
  const lease = await h.manager.voxlUpstream(desktop.id)!();
  assert.equal(h.voxlLaunches.length, 2);
  assert.ok(h.voxlLaunches[1]!.includes(`--port=${lease.port}`));
  assert.deepEqual((await until(h.manager, desktop.id, () => true)).voxl, { state: "ready" });
  lease.release();
});

test("after voxl fails the stream is ready again after a cooldown; three failures in a few minutes stop that until Fast is chosen again", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const h = await harness(t, VOXL);
  const desktop = await h.manager.create({ projectPath: h.appdir, projectRealPath: h.appdir, video: "voxl" });
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready");
  const upstream = h.manager.voxlUpstream(desktop.id)!;
  const cooldown = 30_000;

  // 1: voxl exits on its own; refused while unavailable, then the next viewer may try again.
  const lease = await upstream();
  await atomicWrite(join(desktopRuntimeDir(h.appdir, desktop.id), "voxl.exit"), "1\n");
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "unavailable");
  lease.release();
  await assert.rejects(upstream(), VoxlUnavailableError);
  assert.equal(h.voxlLaunches.length, 1);
  t.mock.timers.tick(cooldown);
  assert.deepEqual(h.manager.get(desktop.id)?.voxl, { state: "ready" });

  // 2 and 3: voxl fails to start; the third failure is not retried after the cooldown.
  h.behaviour = "exits";
  await assert.rejects(upstream(), /exited while starting \(1\)/);
  t.mock.timers.tick(cooldown);
  assert.equal(h.manager.get(desktop.id)?.voxl?.state, "ready");
  await assert.rejects(upstream(), VoxlUnavailableError);
  t.mock.timers.tick(cooldown);
  const given = h.manager.get(desktop.id)?.voxl;
  assert.equal(given?.state, "unavailable");
  assert.match(given?.reason ?? "", /exited while starting/);
  assert.equal(h.voxlLaunches.length, 3);

  // Fast again (PATCH video: voxl on the voxl desktop) looks for voxl at once.
  h.behaviour = "listen";
  assert.notEqual((await h.manager.update(desktop.id, { video: "voxl" })).voxl?.state, "unavailable");
  await until(h.manager, desktop.id, (d) => d.voxl?.state === "ready");
  const again = await upstream();
  assert.equal(h.voxlLaunches.length, 4);
  again.release();
});
