import assert from "node:assert/strict";
import { once } from "node:events";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, test } from "node:test";

import { daemonAnswers, startLocalDaemon, type LocalDaemon } from "./local-daemon";

let root = "";
let socketPath = "";
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), "orq-local-daemon-"));
  socketPath = path.join(root, "daemon.sock");
});
afterEach(() => fs.rmSync(root, { recursive: true, force: true }));

const SERVE = `require("http").createServer((q, s) => { s.end("{}"); if (q.method === "POST") crash(); }).listen(process.argv[1]);`;

function start(script: string, onExit: (reason: string) => void = () => assert.fail("it was stopped, not lost"), stopTimeoutMs?: number): Promise<LocalDaemon> {
  return startLocalDaemon({ command: process.execPath, args: ["-e", script, socketPath], cwd: root, env: process.env, socketPath, onExit, stopTimeoutMs });
}

test("a daemon is up once it answers, and stop() waits until it is gone, however stubborn", async () => {
  const polite = await start(`${SERVE} process.on("SIGTERM", () => { require("fs").writeFileSync("stopped", ""); process.exit(0); });`);
  assert.ok(await daemonAnswers(socketPath));
  await polite.stop();
  assert.ok(fs.existsSync(path.join(root, "stopped")));
  assert.equal(await daemonAnswers(socketPath), false);

  fs.rmSync(socketPath, { force: true });
  const stubborn = await start(`${SERVE} process.on("SIGTERM", () => {});`, undefined, 10);
  await stubborn.stop();
  assert.equal(await daemonAnswers(socketPath), false);
});

test("a daemon that cannot start is an error with what it said", async () => {
  await assert.rejects(start(`console.error("daemon.json is unreadable"); process.exit(1);`), /did not start: it ended with code 1:\s+daemon\.json is unreadable/);
  await assert.rejects(
    startLocalDaemon({ command: path.join(root, "missing"), args: [], cwd: root, env: {}, socketPath, onExit: () => {} }),
    /did not start: .*ENOENT/
  );
});

test("a daemon that accepts the connection and never answers is an error at the deadline", async (t) => {
  const hung = net.createServer().listen(socketPath);
  await once(hung, "listening");
  t.after(() => hung.close());
  await assert.rejects(daemonAnswers(socketPath, AbortSignal.timeout(20)), /does not answer on its socket/);
  await assert.rejects(
    startLocalDaemon({
      command: process.execPath,
      args: ["-e", "process.stdin.resume()"],
      cwd: root,
      env: process.env,
      socketPath,
      onExit: () => {},
      startTimeoutMs: 20
    }),
    /did not start: it does not answer on its socket/
  );
});

test("a daemon that dies later is told, with the reason", async () => {
  let lost: (reason: string) => void = () => {};
  const reason = new Promise<string>((resolve) => (lost = resolve));
  await start(`${SERVE} function crash() { console.error("out of luck"); process.exit(3); }`, lost);
  const { request } = await import("node:http");
  request({ socketPath, method: "POST" }).on("error", () => {}).end();
  assert.match(await reason, /ended with code 3:\s+out of luck/);
});
