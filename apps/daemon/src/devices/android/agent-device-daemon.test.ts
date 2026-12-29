import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";

import { AgentDeviceDaemon, agentDeviceConfig, parseDaemonInfo } from "./agent-device-daemon.ts";

test("agent-device: daemon.json → loopback endpoint; the --config file holds the base URL and token", () => {
  const endpoint = parseDaemonInfo(JSON.stringify({ pid: 1, httpPort: 43210, token: "t0k", version: "0.21.31" }));
  assert.deepEqual(endpoint, { baseUrl: "http://127.0.0.1:43210", token: "t0k" });
  assert.deepEqual(JSON.parse(agentDeviceConfig(endpoint!)), { daemonBaseUrl: "http://127.0.0.1:43210", daemonAuthToken: "t0k" });
  assert.equal(parseDaemonInfo(JSON.stringify({ port: 1, token: "x" })), null);
  assert.equal(parseDaemonInfo(JSON.stringify({ httpPort: 1, token: "" })), null);
  assert.equal(parseDaemonInfo("{"), null);
});

/** A daemon whose start command, once `asked`, goes on until `answer`. */
async function startingDaemon(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "orq-agent-device-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const calls: string[] = [];
  let ask!: () => void;
  let answer!: () => void;
  const asked = new Promise<void>((resolve) => (ask = resolve));
  const answered = new Promise<void>((resolve) => (answer = resolve));
  const daemon = new AgentDeviceDaemon({
    exec: async (_command, [, verb]) => {
      calls.push(verb!);
      if (verb === "devices") {
        ask();
        await answered;
        calls.push("started");
      }
      return { exitCode: 0, stdout: "", stderr: "" };
    },
    nodePath: "node",
    entry: () => "agent-device.mjs",
    env: {},
    stateDir: join(dir, "state"),
    configPath: join(dir, "config.json"),
    logger: { info: () => undefined, warn: () => undefined, error: () => undefined }
  });
  const starting = assert.rejects(daemon.ensure(), /did not start/);
  await asked;
  return { daemon, calls, starting, answer };
}

test("agent-device: a stop during a start stops the daemon once that start ended", async (t) => {
  const { daemon, calls, starting, answer } = await startingDaemon(t);
  const stopping = daemon.stop();
  answer();
  await Promise.all([starting, stopping]);
  assert.deepEqual(calls, ["devices", "started", "daemon"]);
});

test("agent-device: a shutdown during a start does not wait for it", async (t) => {
  const { daemon, calls, starting, answer } = await startingDaemon(t);
  await daemon.close();
  assert.deepEqual(calls, ["devices"]);
  answer();
  await starting;
});
