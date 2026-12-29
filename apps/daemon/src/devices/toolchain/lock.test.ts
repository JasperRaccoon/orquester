import assert from "node:assert/strict";
import { mkdir, readdir, readFile, utimes, writeFile } from "node:fs/promises";
import { join } from "node:path";
import test from "node:test";

import { withTempDir } from "../testing.ts";
import { inspectLock, withLock } from "./lock.ts";

const withDir = (run: (dir: string) => Promise<void>) => withTempDir("orq-lock-", run);

test("lock: the owner pid is published while held and the lock is removed after the run", async () => {
  await withDir(async (dir) => {
    const path = join(dir, ".tool.lock");
    await withLock(path, new AbortController().signal, async () => {
      assert.equal((await readFile(join(path, "pid"), "utf8")).trim(), String(process.pid));
        });
    assert.deepEqual(await readdir(dir), []);
  });
});

test("lock: a young dir with no pid file is held (its owner is between mkdir and the rename); an old one is stale", async () => {
  await withDir(async (dir) => {
    const path = join(dir, ".tool.lock");
    await mkdir(path);
    assert.deepEqual(await inspectLock(path), { state: "held" });
    const abort = new AbortController();
    const cancelled = new Error("install cancelled");
    abort.abort(cancelled);
    await assert.rejects(withLock(path, abort.signal, async () => "ran"), (error) => error === cancelled);
    await writeFile(join(path, "pid"), "");
    const old = (Date.now() - 60_000) / 1000;
    await utimes(path, old, old);
    assert.equal((await inspectLock(path)).state, "stale");
    assert.equal(await withLock(path, new AbortController().signal, async () => "ran"), "ran");
  });
});

test("lock: one whose owner cannot be read is not taken over", async () => {
  await withDir(async (dir) => {
    const path = join(dir, ".tool.lock");
    // A directory stands in for a pid file whose read fails.
    await mkdir(join(path, "pid"), { recursive: true });
    const old = (Date.now() - 60_000) / 1000;
    await utimes(path, old, old);
    await assert.rejects(withLock(path, new AbortController().signal, async () => "ran"), { code: "EISDIR" });
    assert.deepEqual(await readdir(path), ["pid"]);
  });
});

test("lock: a live owner holds it; a dead owner's lock is taken over", async () => {
  await withDir(async (dir) => {
    const path = join(dir, ".tool.lock");
    await mkdir(path);
    await writeFile(join(path, "pid"), String(process.ppid));
    assert.deepEqual(await inspectLock(path), { state: "held" });
    await writeFile(join(path, "pid"), "2147483646");
    assert.equal((await inspectLock(path)).state, "stale");
    assert.equal(await withLock(path, new AbortController().signal, async () => "ran"), "ran");
    assert.deepEqual(await readdir(dir), [], "the stale dir is gone too");
  });
});
