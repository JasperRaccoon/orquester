import assert from "node:assert/strict";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { ModelMissing, speechFiles } from "./models.ts";

test("prewarming never downloads and a truncated download leaves no usable or partial file", async t => {
  const dir = await mkdtemp(join(tmpdir(), "voice-"));
  t.after(() => rm(dir, { force: true, recursive: true }));
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response("short"));
  const files = (download: boolean) => speechFiles(dir, "small", new AbortController().signal, download, () => {});
  await assert.rejects(files(false), ModelMissing);
  assert.equal(fetch.mock.callCount(), 0);
  await assert.rejects(files(true), /Invalid speech model/);
  assert.equal(fetch.mock.callCount(), 1);
  assert.deepEqual(await readdir(dir), []);
});
