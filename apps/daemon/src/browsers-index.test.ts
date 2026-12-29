import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { BrowserManager } from "./browsers.ts";

// browsers.json at a start, and what the first change after it leaves on disk. No Chromium launches.

async function tempIndex(t: test.TestContext): Promise<{ dir: string; indexFile: string }> {
  const dir = await mkdtemp(join(tmpdir(), "orq-browsers-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return { dir, indexFile: join(dir, "browsers.json") };
}

async function started(dir: string, indexFile: string): Promise<BrowserManager> {
  const manager = new BrowserManager({ indexFile, profilesDir: join(dir, "profiles"), resolveChromium: () => "/usr/bin/chromium" });
  await manager.load();
  return manager;
}

const record = (id: string, over: Record<string, unknown> = {}) => ({
  id, projectPath: "/ws/acme/game", url: "http://localhost:3000/", title: id, viewportMode: "desktop", order: 1, createdAt: "2026-01-01T00:00:00.000Z", ...over
});

test("a tab this build cannot read does not hide the others, and every rewrite puts it back", async (t) => {
  const { dir, indexFile } = await tempIndex(t);
  const newer = record("newer", { viewportMode: "tablet", zoom: 2 });
  const a = record("a", { zoom: 3 }); // it reads, with a field this build does not know
  await writeFile(indexFile, JSON.stringify({ version: 1, browsers: [a, newer, record("b")], theme: "kept" }));
  const manager = await started(dir, indexFile);
  assert.deepEqual(manager.list().map((tab) => tab.id), ["a", "b"]);
  await manager.close("b");
  assert.deepEqual(JSON.parse(await readFile(indexFile, "utf8")), { version: 1, browsers: [a, newer], theme: "kept" });
});

test("a tab index that does not parse is moved aside before the first tab is written", async (t) => {
  const { dir, indexFile } = await tempIndex(t);
  await writeFile(indexFile, "{ not json");
  const manager = await started(dir, indexFile);
  await manager.create("/ws/acme/game");
  const aside = (await readdir(dir)).filter((name) => name.startsWith("browsers.json.corrupt-"));
  assert.equal(aside.length, 1);
  assert.equal(await readFile(join(dir, aside[0]!), "utf8"), "{ not json");
  assert.equal(JSON.parse(await readFile(indexFile, "utf8")).browsers.length, 1);
});

test("a tab index that cannot be read is left alone, and tabs still open", async (t) => {
  const { dir, indexFile } = await tempIndex(t);
  // A directory in the file's place: every read fails, for root too.
  await mkdir(indexFile);
  const manager = await started(dir, indexFile);
  await manager.create("/ws/acme/game");
  assert.equal(manager.list().length, 1);
  assert.deepEqual(await readdir(dir), ["browsers.json"]);
});
