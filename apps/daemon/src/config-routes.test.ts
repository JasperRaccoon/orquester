/** The routes that save daemon.json, app.json and remotes.json. */

import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import { testServer } from "./server-testing.ts";

async function harness(t: TestContext) {
  const root = await mkdtemp(join(tmpdir(), "orquester-config-routes-"));
  const app = testServer(root, {}, "local");
  t.after(async () => {
    await app.close();
    await rm(root, { recursive: true, force: true });
  });
  return { root, put: (url: string, payload?: object) => app.inject({ method: "PUT", url, payload }) };
}

const SERVER = { id: "r1", name: "Home", kind: "remote", baseUrl: "https://home.example" };

test("two saves of the app settings at once both land", async (t) => {
  const h = await harness(t);
  await Promise.all([
    h.put("/api/config/app", { agents: { claudeTimeoutMinutes: 20 } }),
    h.put("/api/config/app", { usage: { enabled: false } })
  ]);
  const saved = JSON.parse(await readFile(join(h.root, "app.json"), "utf8"));
  assert.deepEqual([saved.agents.claudeTimeoutMinutes, saved.usage.enabled], [20, false]);
});

test("settings the disk refuses are a server error with its reason, not an invalid config", async (t) => {
  const h = await harness(t);
  // A directory at the file's name: the rename onto it fails.
  for (const file of ["app.json", "remotes.json"]) await mkdir(join(h.root, file));
  for (const answer of [await h.put("/api/config/app", { agents: {} }), await h.put("/api/config/remotes", [SERVER])]) {
    assert.equal(answer.statusCode, 500);
    assert.match(answer.json().message, /EISDIR/);
  }
  const invalid = await h.put("/api/config/app", { agents: "all" });
  assert.deepEqual([invalid.statusCode, invalid.json().code], [400, "INVALID_CONFIG"]);
});

test("a remotes save that is no list is refused and keeps the saved servers", async (t) => {
  const h = await harness(t);
  assert.equal((await h.put("/api/config/remotes", [SERVER])).statusCode, 200);
  const file = join(h.root, "remotes.json");
  const saved = await readFile(file, "utf8");
  for (const body of [{ remotes: [SERVER] }, undefined]) {
    const refused = await h.put("/api/config/remotes", body);
    assert.deepEqual([refused.statusCode, refused.json().code], [400, "INVALID_CONFIG"]);
  }
  assert.equal(await readFile(file, "utf8"), saved);
});

test("an HTTP password shorter than 8 characters is refused and nothing is saved", async (t) => {
  const h = await harness(t);
  const refused = await h.put("/api/config/daemon", { transports: { http: { enabled: true, password: "1234567" } } });
  assert.deepEqual(refused.json(), { code: "INVALID_CONFIG", message: "The password needs at least 8 characters." });
  assert.equal(refused.statusCode, 400);
  assert.equal(existsSync(join(h.root, "daemon.json")), false);
});
