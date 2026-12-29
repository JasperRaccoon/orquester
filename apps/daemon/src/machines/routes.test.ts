import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

import Fastify from "fastify";
import { machineRoutes, type MachineResponse, type MachinesResponse, type PairMachineOverSshResponse, type RemoveMachineResponse, type WakeMachineResponse } from "@orquester/api";
import { PRINCIPAL_TOKEN_HEADER } from "@orquester/api/agent-chat";
import { machinesStorePath } from "@orquester/config";

import { boxRecord } from "../boxes/remote/exec/testing.ts";
import { mintPrincipalToken, registerPrincipalHook } from "../mcp/principal.ts";
import { MachineRegistry, type MachineBoxSource } from "./registry.ts";
import { registerMachineRoutes } from "./routes.ts";
import { MachinePolicyStore } from "./store.ts";
import { createTailnetReader } from "./tailscale-peers.ts";

const STATUS = readFileSync(new URL("./fixtures/localapi-status.json", import.meta.url), "utf8");
const JASPER = "ts:nJASPER000CNTRL";
const MAC = "ts:nMAC000000CNTRL";

async function harness(t: test.TestContext, options: { machinesJson?: string; leftovers?: string[] } = {}) {
  const dir = await mkdtemp(join(tmpdir(), "orq-machine-routes-"));
  const file = machinesStorePath(dir);
  if (options.machinesJson !== undefined) {
    await mkdir(dirname(file), { recursive: true });
    await writeFile(file, options.machinesJson);
  }
  const store = new MachinePolicyStore({ path: file, logger: { warn: () => undefined, error: () => undefined } });
  const records = [boxRecord("byo-jasper", { provider: "byo", purpose: "machine", machineName: "jasper", state: "ready" })];
  const removed: string[] = [];
  const restarted: string[] = [];
  const boxes: MachineBoxSource = {
    byoRecords: () => records,
    connection: (boxId) => (boxId === "byo-jasper" ? { connected: true, hostname: "jasper", os: "linux", elevated: true } : null),
    summary: () => undefined,
    onChange: () => () => undefined,
    setDeviceHost: async () => undefined,
    release: async () => undefined
  };
  const registry = new MachineRegistry({
    store,
    boxes,
    readTailnet: createTailnetReader({ localApi: async () => STATUS, cli: () => Promise.reject(new Error("unused")) }),
    publish: () => undefined,
    pollMs: 3_600_000,
    logger: { warn: () => undefined }
  });
  await registry.start();
  const app = Fastify();
  registerPrincipalHook(app);
  registerMachineRoutes(app, {
    registry,
    boxes: {
      removeBox: async (boxId) => {
        removed.push(boxId);
        records.splice(records.findIndex((record) => record.id === boxId), 1);
        return { uninstalled: true, ...(options.leftovers ? { leftovers: options.leftovers } : {}) };
      },
      pairingEnabled: () => true
    },
    restart: async (machine) => {
      restarted.push(machine.id);
      return { restarting: true };
    },
    logger: { error: () => undefined }
  });
  t.after(async () => {
    await app.close();
    await registry.stop();
    await rm(dir, { recursive: true, force: true });
  });
  /** A request as an agent chat's tool makes it (a fresh single-use principal token). */
  const asAgent = (method: "GET" | "PATCH" | "POST" | "DELETE", url: string, payload?: unknown) => {
    const minted = mintPrincipalToken({ kind: "agent", threadId: "chat-1", projectPath: "" });
    return app.inject({ method, url, headers: { [PRINCIPAL_TOKEN_HEADER]: minted.token }, ...(payload !== undefined ? { payload: payload as object } : {}) }).finally(() => minted.release());
  };
  return { app, registry, store, file, removed, restarted, asAgent };
}

test("a pairing's settings replace the saved ones, so a wrong user from an earlier attempt is not reused; only the owner sees them", async (t) => {
  const { app, asAgent } = await harness(t);
  const saved = async () => ((await app.inject({ method: "GET", url: machineRoutes.machine(MAC) })).json() as MachineResponse).machine.sshOverrides;
  await app.inject({ method: "POST", url: machineRoutes.pairSsh(MAC), payload: { user: "usuario", port: 2222 } });
  assert.deepEqual(await saved(), { user: "usuario", port: 2222 });
  await app.inject({ method: "PATCH", url: machineRoutes.machine(MAC), payload: { visibility: "free", capabilities: { commands: true } } });
  const asSeenByAgent = await asAgent("GET", machineRoutes.machine(MAC));
  assert.equal(asSeenByAgent.statusCode, 200);
  assert.equal((asSeenByAgent.json() as MachineResponse).machine.sshOverrides, undefined, "agents never see them");
  await app.inject({ method: "POST", url: machineRoutes.pairSsh(MAC), payload: { port: 2222 } });
  assert.deepEqual(await saved(), { port: 2222 }, "the user left blank is cleared");
});

test("only the owner restarts a paired machine; an agent's restart never reaches it", async (t) => {
  const { app, restarted, asAgent } = await harness(t);
  const refused = await asAgent("POST", machineRoutes.restart(JASPER));
  assert.equal(refused.statusCode, 403);
  assert.equal(refused.json().code, "MACHINE_OWNER_ONLY");
  assert.deepEqual(restarted, []);
  const owner = await app.inject({ method: "POST", url: machineRoutes.restart(JASPER) });
  assert.deepEqual(owner.json(), { restarting: true });
  assert.deepEqual(restarted, [JASPER]);
});

test("agents see only machines they may use: Hidden ones answer 404 like an unknown id, and only the owner changes a machine", async (t) => {
  const { app, asAgent } = await harness(t);
  // The owner: every peer, the daemon's own host and the paired machine (migrated to Ask first).
  const owner = (await app.inject({ method: "GET", url: machineRoutes.list })).json() as MachinesResponse;
  assert.ok(owner.machines.some((machine) => machine.self));
  assert.equal(owner.machines.find((machine) => machine.id === MAC)?.visibility, "hidden");
  assert.equal(owner.machines.find((machine) => machine.id === JASPER)?.visibility, "ask");
  assert.equal(owner.machines.find((machine) => machine.id === JASPER)?.sudo.passwordless, true);

  const listed = (await asAgent("GET", machineRoutes.list)).json() as MachinesResponse;
  assert.deepEqual(listed.machines.map((machine) => machine.id), [JASPER]);
  const hidden = await asAgent("GET", machineRoutes.machine(MAC));
  const unknown = await asAgent("GET", machineRoutes.machine("ts:nNOSUCH0000CNTRL"));
  assert.equal(hidden.statusCode, 404);
  assert.deepEqual(hidden.json(), unknown.json());

  const patched = await asAgent("PATCH", machineRoutes.machine(JASPER), { visibility: "free" });
  assert.equal(patched.statusCode, 403);
  assert.equal(patched.json().code, "MACHINE_OWNER_ONLY");
  assert.equal((await asAgent("POST", machineRoutes.pairSsh(MAC), {})).statusCode, 404, "a Hidden machine is not even there to pair");
  assert.equal((await asAgent("DELETE", machineRoutes.machine(JASPER))).statusCode, 403);

  const bad = await app.inject({ method: "PATCH", url: machineRoutes.machine(MAC), payload: { visibility: "public" } });
  assert.equal(bad.statusCode, 400);
  const shown = await app.inject({ method: "PATCH", url: machineRoutes.machine(MAC), payload: { visibility: "free", capabilities: { commands: true } } });
  assert.equal(shown.statusCode, 200, shown.body);
  assert.deepEqual(((await asAgent("GET", machineRoutes.list)).json() as MachinesResponse).machines.map((machine) => machine.id).sort(), [JASPER, MAC].sort());
});

test("pairing and waking without their features answer a named problem; removing a paired machine unpairs it and resets its policy", async (t) => {
  const { app, removed } = await harness(t);
  const pair = (await app.inject({ method: "POST", url: machineRoutes.pairSsh(MAC), payload: { user: "mapacho", port: 22 } })).json() as PairMachineOverSshResponse;
  assert.equal(pair.status, "failed");
  assert.equal(pair.status === "failed" && pair.problem.code, "pair-bootstrap-failed");
  assert.ok(pair.status === "failed" && pair.problem.fix);
  const again = await app.inject({ method: "POST", url: machineRoutes.pairSsh(JASPER), payload: {} });
  assert.equal(again.json().code, "MACHINE_ALREADY_PAIRED");
  const wake = (await app.inject({ method: "POST", url: machineRoutes.wake(JASPER) })).json() as WakeMachineResponse;
  assert.deepEqual([wake.sent, wake.via, wake.problem?.code], [false, null, "wake-unavailable"]);

  await app.inject({ method: "PATCH", url: machineRoutes.machine(JASPER), payload: { visibility: "free" } });
  const gone = await app.inject({ method: "DELETE", url: machineRoutes.machine(JASPER) });
  assert.deepEqual(gone.json(), { uninstalled: true, problems: [] });
  assert.deepEqual(removed, ["byo-jasper"]);
  const after = (await app.inject({ method: "GET", url: machineRoutes.machine(JASPER) })).json();
  assert.deepEqual([after.machine.state, after.machine.visibility, after.machine.boxId], ["not-paired", "hidden", null]);
});

test("a policy change that could not be written is an error and does not stay; the next one is saved", async (t) => {
  const { app, store, file } = await harness(t);
  await store.flush();
  const url = machineRoutes.machine(JASPER);
  // A directory in the file's place: no write can replace it.
  await rm(file);
  await mkdir(file);
  const failed = await app.inject({ method: "PATCH", url, payload: { visibility: "free" } });
  assert.equal(failed.statusCode, 500);
  assert.match(failed.json().message, /^Machine settings can't be saved: machines\.json could not be written \(E[A-Z]+\)\.$/);
  await rm(file, { recursive: true });
  const other = await app.inject({ method: "PATCH", url: machineRoutes.machine(MAC), payload: { visibility: "ask" } });
  assert.equal(other.statusCode, 200, other.body);
  assert.equal(((await app.inject({ method: "GET", url })).json() as MachineResponse).machine.visibility, "ask", "the refused change is not taken up later");
  assert.equal(JSON.parse(readFileSync(file, "utf8")).machines[MAC].visibility, "ask");
});

test("a paired machine is removed even when its settings cannot be saved, and the answer names what could not be cleaned up", async (t) => {
  const { app, removed } = await harness(t, { machinesJson: "{oops", leftovers: ["/etc/systemd/system/ssh.service.d/orquester-oom.conf"] });
  const gone = await app.inject({ method: "DELETE", url: machineRoutes.machine(JASPER) });
  assert.equal(gone.statusCode, 200, gone.body);
  assert.deepEqual(removed, ["byo-jasper"]);
  const { uninstalled, problems } = gone.json() as RemoveMachineResponse;
  assert.equal(uninstalled, true);
  assert.deepEqual(problems.map((problem) => problem.code), ["sudo-unavailable", "settings-not-saved"]);
  assert.match(problems[0]!.message, /ssh\.service\.d\/orquester-oom\.conf/);
  assert.match(problems[1]!.message, /machines\.json was corrupt/);
});

test("an agent wakes only a Free-use machine through the route, with an agent's senders; the owner wakes any with any sender", async (t) => {
  const { app, registry, asAgent } = await harness(t);
  const asked: { machineId: string; agent: boolean }[] = [];
  registry.setWake({
    canWake: () => ({ canWake: true }),
    wake: async (machineId, options) => {
      asked.push({ machineId, agent: options?.agent === true });
      return { sent: true, via: "ts:nMINIPC0000CNTRL" };
    }
  });
  // jasper is Ask first: an agent needs wake_machine's card, which the route cannot stand in for.
  const refused = await asAgent("POST", machineRoutes.wake(JASPER));
  assert.equal(refused.statusCode, 403);
  assert.equal(refused.json().code, "MACHINE_APPROVAL_REQUIRED");
  assert.deepEqual(asked, []);
  assert.equal((await app.inject({ method: "POST", url: machineRoutes.wake(JASPER) })).statusCode, 200);
  await app.inject({ method: "PATCH", url: machineRoutes.machine(JASPER), payload: { visibility: "free" } });
  assert.equal((await asAgent("POST", machineRoutes.wake(JASPER))).statusCode, 200);
  assert.deepEqual(asked, [
    { machineId: JASPER, agent: false },
    { machineId: JASPER, agent: true }
  ]);
});
