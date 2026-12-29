import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, readlink, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import test from "node:test";
import type { FsUploadResponse, SessionUploadResponse } from "@orquester/api";
import { testServer } from "./server-testing.ts";

// `POST /api/fs/upload` (the file browser's uploads and the chat's "Save to project…"): what an upload that
// does not land answers, and that "error" never replaces what is already there. Then the name a terminal upload
// (`POST /api/sessions/:id/upload`) is stored under.

async function harness(services: Record<string, unknown> = {}) {
  const root = await mkdtemp(join(tmpdir(), "orquester-fs-upload-"));
  const project = join(root, "ws", "proj");
  await mkdir(project, { recursive: true });
  const app = testServer(root, services, "local");
  const upload = (relativePath: string, body: string, onConflict = "error") =>
    app.inject({
      method: "POST",
      url: `/api/fs/upload?destDir=${encodeURIComponent(project)}&relativePath=${encodeURIComponent(relativePath)}&onConflict=${onConflict}`,
      headers: { "content-type": "application/octet-stream" },
      payload: Buffer.from(body)
    });
  return {
    app,
    project,
    upload,
    close: async () => {
      await app.close();
      await rm(root, { recursive: true, force: true });
    }
  };
}

test("onConflict error never replaces what is there: of racing uploads to one name exactly one lands, and a link is never written through", async (t) => {
  const h = await harness();
  t.after(() => h.close());
  const answers = await Promise.all(Array.from({ length: 8 }, (_, index) => h.upload("art/cat.png", `upload ${index}`)));
  const bodies = answers.map((answer) => answer.json() as FsUploadResponse);
  const landed = bodies.filter((body) => body.conflict !== true);
  assert.equal(landed.length, 1, JSON.stringify(bodies));
  assert.ok(bodies.filter((body) => body.conflict === true).every((body) => body.conflictKind === "file"));
  // What is on disk is the one upload that said it landed.
  const winner = answers.findIndex((answer) => (answer.json() as FsUploadResponse).conflict !== true);
  assert.equal(await readFile(join(h.project, "art", "cat.png"), "utf8"), `upload ${winner}`);

  // A dangling link at the name is an entry too: kept, not replaced.
  await symlink(join(h.project, "nowhere.png"), join(h.project, "art", "link.png"));
  assert.equal((await h.upload("art/link.png", "x")).json().conflictKind, "file");
  await assert.rejects(readFile(join(h.project, "nowhere.png")));
  assert.deepEqual((await readdir(join(h.project, "art"))).sort(), ["cat.png", "link.png"], "no temp file left behind");
});

test('"Keep both" on a link takes a new name beside the link; the link and its target stay as they were', async (t) => {
  const h = await harness();
  t.after(() => h.close());
  const [art, other] = [join(h.project, "art"), join(h.project, "other")];
  await mkdir(art);
  await mkdir(other);
  await writeFile(join(other, "cat.png"), "target");
  await symlink(join(other, "cat.png"), join(art, "cat.png"));
  await symlink(join(other, "gone.png"), join(art, "dangling.png"));

  for (const name of ["cat.png", "dangling.png"]) {
    const kept = (await h.upload(`art/${name}`, name, "rename")).json() as FsUploadResponse;
    assert.equal(kept.path, join(art, kept.name));
    assert.equal(await readFile(kept.path, "utf8"), name);
  }
  assert.equal((await readdir(art)).length, 4);
  assert.equal(await readlink(join(art, "cat.png")), join(other, "cat.png"));
  assert.equal(await readlink(join(art, "dangling.png")), join(other, "gone.png"));
  assert.deepEqual(await readdir(other), ["cat.png"]);
  assert.equal(await readFile(join(other, "cat.png"), "utf8"), "target");
});

test("a file where the path needs a folder is conflictKind parent; one at the name itself is file", async (t) => {
  const h = await harness();
  t.after(() => h.close());
  await writeFile(join(h.project, "art"), "a file named like the folder");
  const parent = await h.upload("art/cat.png", "x");
  assert.equal(parent.statusCode, 200);
  assert.deepEqual(parent.json(), { path: "", name: "cat.png", size: 0, conflict: true, conflictKind: "parent" });
  // Told before the body is read: the connection is closed rather than drained.
  assert.equal(parent.headers.connection, "close");
  assert.equal((await h.upload("art/deeper/cat.png", "x", "rename")).json().conflictKind, "parent");
  assert.equal((await h.upload("art", "x")).json().conflictKind, "file");
});

test("a terminal upload with a name as long as the disk allows is stored under a name cut before its extension", async (t) => {
  const h = await harness({ sessions: { get: (id: string) => ({ id, kind: "shell" }) } });
  t.after(() => h.close());
  const send = async (name: string) => {
    const res = await h.app.inject({
      method: "POST",
      url: `/api/sessions/s1/upload?name=${name}`,
      headers: { "content-type": "application/octet-stream" },
      payload: Buffer.from("bytes")
    });
    assert.equal(res.statusCode, 200, res.body);
    const stored = res.json() as SessionUploadResponse;
    assert.equal(await readFile(stored.path, "utf8"), "bytes");
    assert.equal(basename(stored.path), stored.name);
    return stored.name.slice(9);
  };
  assert.equal(await send(`${"a".repeat(251)}.png`), `${"a".repeat(242)}.png`);
  assert.equal(await send(`a.${"b".repeat(253)}`), `a.${"b".repeat(244)}`);
  assert.equal(await send("notes.txt"), "notes.txt");
});
