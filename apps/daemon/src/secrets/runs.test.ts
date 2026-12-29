import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import test, { type TestContext } from "node:test";

import { USER_PRINCIPAL } from "@orquester/api/agent-chat";

import type { BoxConnection, BoxExecOptions } from "../boxes/contracts.ts";
import { createMasker, SecretRuns, type SecretRunMachinesPort } from "./runs.ts";
import { SecretsError, SecretsService } from "./service.ts";

const quiet = { warn: () => {}, error: () => {} };
const VALUE = "hunter2-Sup3r";

async function setup(t: TestContext, machines: SecretRunMachinesPort | null = null) {
  const root = await mkdtemp(join(tmpdir(), "orquester-secret-runs-"));
  const workspacesDir = join(root, "workspaces");
  const project = join(workspacesDir, "acme", "app");
  await mkdir(join(project, "sub"), { recursive: true });
  const service = new SecretsService({
    file: join(root, "secrets.json"),
    workspacesDir: () => workspacesDir,
    fsRoot: () => workspacesDir,
    git: { topLevel: async () => null, remoteUrl: async () => null },
    enabled: () => true,
    logger: quiet
  });
  await service.load();
  const secret = await service.create({ name: "KS_PASS", value: VALUE, projectPath: project }, USER_PRINCIPAL);
  const runs = new SecretRuns({ secrets: service, machines: () => machines, hostEnv: () => ({ PATH: process.env.PATH ?? "/usr/bin:/bin" }) });
  // Runs stop, and the `lastUsedAt` writes they started land, before the directory goes.
  t.after(async () => {
    await runs.shutdown();
    await service.flush();
    await rm(root, { recursive: true, force: true });
  });
  return { service, runs, secret, project };
}

test("a host run gets the secret in its environment and answers its output with every spelling of it masked", async (t) => {
  const { service, runs, secret, project } = await setup(t);
  const command = 'printf "%s|" "$KS_PASS"; printf "%s" "$KS_PASS" | base64; printf "%s|%s" "$PLAIN" "$(pwd)"';
  await service.addAllowed(secret.id, { command, cwd: "sub", envNames: ["PLAIN"] }, USER_PRINCIPAL);
  const started = await runs.start({ threadId: "t-1", projectPath: project, body: { secrets: ["KS_PASS"], command, env: { PLAIN: "visible" }, cwd: "sub" } });
  const run = await runs.read(started.runId, "t-1", 30_000);
  assert.equal(run.status, "succeeded");
  assert.equal(run.exitCode, 0);
  assert.ok(!run.output.includes(VALUE));
  assert.ok(!run.output.includes(Buffer.from(VALUE).toString("base64").slice(0, 12)));
  assert.match(run.output, /^«secret:KS_PASS»\|«secret:KS_PASS»/);
  assert.ok(run.output.endsWith(`visible|${join(project, "sub")}`));
  // Another chat does not see it.
  await assert.rejects(runs.read(started.runId, "t-2", 0), (error: unknown) => error instanceof SecretsError && error.code === "RUN_NOT_FOUND");
});

test("a command the secret does not allow is refused unless the owner approved it; Always allow lets it run on its own next time", async (t) => {
  const { runs, project } = await setup(t);
  const body = { secrets: ["KS_PASS"], command: "test -n \"$KS_PASS\"" };
  await assert.rejects(runs.start({ threadId: "t-1", projectPath: project, body }), (error: unknown) => error instanceof SecretsError && error.code === "COMMAND_NOT_ALLOWED");
  const approved = await runs.start({ threadId: "t-1", projectPath: project, body, approved: { remember: true } });
  assert.equal((await runs.read(approved.runId, "t-1", 30_000)).status, "succeeded");
  const again = await runs.start({ threadId: "t-1", projectPath: project, body });
  assert.equal((await runs.read(again.runId, "t-1", 30_000)).status, "succeeded");
  // A different command is still refused.
  await assert.rejects(runs.start({ threadId: "t-1", projectPath: project, body: { ...body, command: "env" } }), (error: unknown) => error instanceof SecretsError && error.code === "COMMAND_NOT_ALLOWED");
});

test("plain variables that change which code runs, and a cwd outside the project, are refused before anything starts", async (t) => {
  const { runs, project } = await setup(t);
  const base = { secrets: ["KS_PASS"], command: "true" };
  for (const body of [{ ...base, env: { LD_PRELOAD: "/tmp/x.so" } }, { ...base, env: { KS_PASS: "shadow" } }, { ...base, cwd: "/" }, { ...base, cwd: "../.." }]) {
    await assert.rejects(runs.start({ threadId: "t-1", projectPath: project, body, approved: { remember: false } }), (error: unknown) => error instanceof SecretsError && error.status === 400, JSON.stringify(body));
  }
});

test("cancel stops a running run; its chat closing stops it too", async (t) => {
  const { runs, project } = await setup(t);
  const body = { secrets: ["KS_PASS"], command: "sleep 30" };
  const one = await runs.start({ threadId: "t-1", projectPath: project, body, approved: { remember: false } });
  assert.equal(runs.cancel(one.runId, "t-1").status, "cancelled");
  const two = await runs.start({ threadId: "t-2", projectPath: project, body, approved: { remember: false } });
  runs.chatClosed("t-2");
  assert.equal((await runs.read(two.runId, null, 0)).status, "cancelled");
});

// ---------------------------------------------------------------------------
// A paired machine
// ---------------------------------------------------------------------------

class FakeProcess extends EventEmitter {
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  readonly pid = 42;
  readonly procId: string | null = null;
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;
  killed = false;
  readonly signals: string[] = [];
  kill(signal: NodeJS.Signals = "SIGTERM"): boolean {
    this.signals.push(signal);
    return true;
  }
  resize(): void {}
}

function fakeMachine() {
  const execs: { options: BoxExecOptions; process: FakeProcess }[] = [];
  const attaches: { procId: string; from: number; process: FakeProcess }[] = [];
  const status = new Set<(connected: boolean) => void>();
  const connection = {
    connected: true,
    sys: { os: "linux" },
    exec(options: BoxExecOptions) {
      const process = new FakeProcess();
      execs.push({ options, process });
      queueMicrotask(() => process.emit("spawn"));
      return process;
    },
    attach(procId: string, from: number) {
      const process = new FakeProcess();
      attaches.push({ procId, from, process });
      return process;
    },
    onStatus(listener: (connected: boolean) => void) {
      status.add(listener);
      return () => status.delete(listener);
    },
    request: async () => ({})
  };
  const port: SecretRunMachinesPort = {
    forRun: (machineId) =>
      machineId === "ts:pc" ? { ok: true, name: "jasper-pc", connection: connection as unknown as BoxConnection } : { ok: false, status: 404, code: "MACHINE_NOT_FOUND", message: "No such machine." },
    name: () => "jasper-pc"
  };
  return { port, execs, attaches, reconnect: () => [...status].forEach((listener) => listener(true)) };
}

test("a machine run of a project secret: env only, detached, re-followed from the last byte after a dropped link", async (t) => {
  const machine = fakeMachine();
  const { service, runs, secret, project } = await setup(t, machine.port);
  const command = "python3 -u tools/monetization/build.py --play-alias arakuma";
  await service.addAllowed(secret.id, { command: "python3 -u tools/monetization/build.py *", machineId: "ts:pc", cwd: "/home/jasper/arcade" }, USER_PRINCIPAL);
  await assert.rejects(runs.start({ threadId: "t-1", projectPath: project, body: { secrets: ["KS_PASS"], command } }), (error: unknown) => error instanceof SecretsError && error.code === "COMMAND_NOT_ALLOWED");

  const started = await runs.start({ threadId: "t-1", projectPath: project, body: { secrets: ["KS_PASS"], command, machineId: "ts:pc", cwd: "/home/jasper/arcade" } });
  assert.equal(started.machineName, "jasper-pc");
  const [{ options, process }] = machine.execs as [{ options: BoxExecOptions; process: FakeProcess }];
  assert.equal(options.env?.KS_PASS, VALUE);
  assert.ok(!JSON.stringify([options.command, options.args]).includes(VALUE));
  assert.equal(options.detach?.procId, started.runId);
  assert.equal(options.cwd, "/home/jasper/arcade");

  process.stdout.write(`signing with ${VALUE.slice(0, 5)}`);
  await new Promise((resolve) => setImmediate(resolve));
  // The start of the value is held back while the rest may still come.
  assert.ok(!(await runs.read(started.runId, "t-1", 0)).output.includes(VALUE.slice(0, 5)));
  process.emit("detached");
  machine.reconnect();
  const [attached] = machine.attaches;
  assert.equal(attached?.procId, started.runId);
  assert.equal(attached?.from, Buffer.byteLength(`signing with ${VALUE.slice(0, 5)}`));
  attached!.process.stdout.write(`${VALUE.slice(5)} done\n`);
  attached!.process.emit("exit", 0, null);
  const ended = await runs.read(started.runId, "t-1", 30_000);
  assert.equal(ended.status, "succeeded");
  assert.equal(ended.output, "signing with «secret:KS_PASS» done\n");
});

test("the masker drops the cut start of a tail and masks values split across chunks", () => {
  const masker = createMasker({ A_KEY: "abcdefgh" });
  assert.equal(masker.mask(Buffer.from("efgh tail abcdefgh"), false, true).includes("efgh"), false);
  assert.equal(masker.mask(Buffer.from("x abcd"), true, false), "x ");
  assert.equal(masker.mask(Buffer.from("x abcd"), false, false), "x abcd");
  assert.equal(masker.mask(Buffer.from("x abcdefgh y"), false, false), "x «secret:A_KEY» y");
});

test("the masker masks a complete value whole where a running end is held back and where a cut tail starts", () => {
  // Its last character could start it again; its hex spelling (22 bytes) decides how much of a cut tail goes.
  const masker = createMasker({ A_KEY: "s3cr3t-keys" });
  assert.equal(masker.mask(Buffer.from("pw s3cr3t-keys"), true, false), "pw «secret:A_KEY»");
  assert.equal(masker.mask(Buffer.from(`${"x".repeat(20)}s3cr3t-keys tail`), false, true), "«secret:A_KEY» tail");
  // What follows the complete value may start another one: it stays held back.
  const overlap = createMasker({ A_KEY: "abcd1234", B_KEY: "1234wxyz" });
  assert.equal(overlap.mask(Buffer.from("[abcd1234wx"), true, false), "[«secret:A_KEY»");
});

test("the masker catches a value inside a longer base64 text, its trimmed form, and overlapping values", () => {
  const basic = Buffer.from("jasper:hunter2-Sup3r").toString("base64");
  const masker = createMasker({ PASS: "hunter2-Sup3r\n" });
  const masked = masker.mask(Buffer.from(`Authorization: Basic ${basic}\nraw hunter2-Sup3r end`), false, false);
  assert.ok(!masked.includes("hunter2"));
  // What is left of the base64 around the masked middle does not decode to the value.
  assert.ok(!Buffer.from(masked.replace(/[^A-Za-z0-9+/=]/g, ""), "base64").toString("latin1").includes("Sup3r"));
  const overlap = createMasker({ A_KEY: "abcd1234", B_KEY: "1234wxyz" });
  assert.equal(overlap.mask(Buffer.from("[abcd1234wxyz]"), false, false), "[«secret:A_KEY»]");
});

test("a stop sent while the machine's link is down reaches the process when the link is back; an earlier daemon's runs are stopped too", async (t) => {
  const signals: { procId: string; signal: string }[] = [];
  const released: string[] = [];
  const connect = new Set<(connection: BoxConnection) => void>();
  const link = {
    boxId: "box-1",
    connected: true,
    sys: { os: "linux" },
    exec: () => {
      const process = new FakeProcess();
      queueMicrotask(() => process.emit("spawn"));
      return process;
    },
    attach: (procId: string) => {
      const handle = new FakeProcess();
      attached.set(procId, handle);
      return handle;
    },
    onStatus: () => () => {},
    request: async (method: string, params: { procId: string; signal?: string }) => {
      if (!link.connected) throw new Error("link down");
      if (method === "proc.signal") signals.push({ procId: params.procId, signal: params.signal! });
      if (method === "proc.release") released.push(params.procId);
      if (method === "proc.list") {
        return [...listed, { procId: "srun_fromanearlierlife", running: true, outputBytes: 10 }, { procId: "job-not-ours", running: true, outputBytes: 0 }];
      }
      return undefined;
    }
  };
  const attached = new Map<string, FakeProcess>();
  const listed: { procId: string; running: boolean; outputBytes: number }[] = [];
  const port: SecretRunMachinesPort = { forRun: () => ({ ok: true, name: "jasper-pc", connection: link as unknown as BoxConnection }), name: () => "jasper-pc" };
  const root = await mkdtemp(join(tmpdir(), "orquester-secret-runs-"));
  const service = new SecretsService({
    file: join(root, "secrets.json"),
    workspacesDir: () => root,
    fsRoot: () => root,
    git: { topLevel: async () => null, remoteUrl: async () => null },
    enabled: () => true,
    logger: quiet
  });
  await service.load();
  await service.create({ name: "KS_PASS", value: VALUE }, USER_PRINCIPAL);
  const runs = new SecretRuns({
    secrets: service,
    machines: () => port,
    links: { connected: () => [], onConnect: (listener) => (connect.add(listener), () => connect.delete(listener)) }
  });
  t.after(async () => {
    await runs.shutdown();
    await service.flush();
    await rm(root, { recursive: true, force: true });
  });
  const started = await runs.start({ threadId: "t-1", projectPath: null, body: { secrets: ["KS_PASS"], command: "sleep 600", machineId: "ts:pc" }, approved: { remember: false } });
  link.connected = false;
  assert.equal(runs.cancel(started.runId, "t-1").status, "cancelled");
  assert.equal(signals.length, 0);
  // The machine still runs it when the link is back.
  listed.push({ procId: started.runId, running: true, outputBytes: 0 });
  link.connected = true;
  for (const listener of connect) listener(link as unknown as BoxConnection);
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(signals.map((entry) => entry.procId).sort(), [started.runId, "srun_fromanearlierlife"].sort());
  assert.ok(signals.every((entry) => entry.signal === "SIGKILL"));
  assert.ok(!signals.some((entry) => entry.procId === "job-not-ours"));
  // Its buffer is freed once it has exited, not before (the machine refuses a running one).
  assert.ok(!released.includes(started.runId));
  attached.get(started.runId)!.emit("exit", null, "SIGKILL");
  await new Promise((resolve) => setImmediate(resolve));
  assert.ok(released.includes(started.runId));
});
