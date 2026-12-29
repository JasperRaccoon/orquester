import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { chmod, link, mkdir, mkdtemp, readFile, readdir, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import Fastify from "fastify";
import yauzl from "yauzl";

import { storageRoutes } from "@orquester/api";

import { resolveZipTool } from "../zip.ts";
import { registerStorageActionRoutes, type RootRemoval } from "./action-routes.ts";
import { createStorageGuard } from "./guard.ts";

interface Harness {
  root: string;
  appdir: string;
  workspaces: string;
  inject: ReturnType<typeof Fastify>["inject"];
  /** Every dependency call, in order. */
  calls: string[];
  /** Whether each closeTreeUsers call saw its tree still on disk. */
  closedWhileExisting: boolean[];
}

async function harness(
  t: test.TestContext,
  options: { supported?: boolean; removeAsRoot?: (path: string) => Promise<RootRemoval> } = {}
): Promise<Harness> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "orq-storage-routes-")));
  const appdir = join(root, "var", "lib", "orquester");
  const workspaces = join(appdir, "workspaces");
  await mkdir(join(workspaces, "acme", "game", "build"), { recursive: true });
  await mkdir(join(appdir, ".ssh"), { recursive: true });
  await mkdir(join(appdir, "daemon"), { recursive: true });
  await mkdir(join(root, "data", "foo", "nested"), { recursive: true });
  await writeFile(join(appdir, ".ssh", "id_ed25519"), "KEY");
  await writeFile(join(root, "data", "foo", "nested", "a.txt"), "alpha");
  await writeFile(join(root, "data", "foo", "b.bin"), Buffer.from([0, 1, 2, 250]));
  const guard = createStorageGuard({
    rootDir: root,
    mountPoints: () => [
      { path: root, readOnly: false },
      { path: join(root, "data"), readOnly: false }
    ],
    appdir,
    homeDir: appdir,
    workspacesDir: () => workspaces,
    fsRoot: () => workspaces,
    daemonCheckoutDir: join(root, "opt", "orquester"),
    toolDirs: []
  });
  const calls: string[] = [];
  const closedWhileExisting: boolean[] = [];
  const app = Fastify();
  registerStorageActionRoutes(app, {
    guard,
    supported: options.supported ?? true,
    tree: {
      sizeOf: (path) => (calls.push(`sizeOf ${path}`), 4096),
      applyDelete: async (path) => void calls.push(`applyDelete ${path}`),
      // Reports which of the fixture's entries under `path` it was told are gone.
      applyPartialDelete: async (path, exists) => {
        const gone: string[] = [];
        for (const entry of ["b.bin", "nested", "nested/a.txt"]) if (!(await exists(join(path, entry)))) gone.push(entry);
        calls.push(`applyPartialDelete ${path} gone=${gone.join(",")}`);
        return gone.length > 0 ? 4 : 0;
      },
      applyRename: async (from, to) => void calls.push(`applyRename ${from} ${to}`)
    },
    closeTreeUsers: async (canonicalPath, rawPath) => {
      calls.push(`closeTreeUsers ${canonicalPath} ${rawPath}`);
      closedWhileExisting.push(existsSync(canonicalPath));
    },
    notifyWorkspacesChanged: async (dir) => void calls.push(`notify ${dir}`),
    removeAsRoot: options.removeAsRoot ?? (async (path) => (calls.push(`removeAsRoot ${path}`), { ok: false, reason: "unavailable" }))
  });
  t.after(async () => {
    await app.close();
    await rm(root, { recursive: true, force: true });
  });
  return { root, appdir, workspaces, inject: app.inject.bind(app), calls, closedWhileExisting };
}

const del = (h: Harness, payload: object) => h.inject({ method: "POST", url: storageRoutes.delete, payload });
const ren = (h: Harness, payload: object) => h.inject({ method: "POST", url: storageRoutes.rename, payload });
const download = (h: Harness, path: string) =>
  h.inject({ method: "GET", url: `${storageRoutes.download}?path=${encodeURIComponent(path)}` });

test("delete outside the workspaces root needs the typed name, then frees the scanned size", async (t) => {
  const h = await harness(t);
  const target = join(h.root, "data", "foo");

  const mismatch = await del(h, { path: target, confirm: "fo" });
  assert.equal(mismatch.statusCode, 400);
  assert.equal(mismatch.json().code, "STORAGE_CONFIRM_MISMATCH");
  const missing = await del(h, { path: target });
  assert.equal(missing.json().code, "STORAGE_CONFIRM_MISMATCH");
  assert.ok(existsSync(target));
  assert.deepEqual(h.calls, []);

  const ok = await del(h, { path: target, confirm: "foo" });
  assert.equal(ok.statusCode, 200);
  assert.deepEqual(ok.json(), { ok: true, freedBytes: 4096 });
  assert.equal(existsSync(target), false);
  // A project symlinked out here roots its sessions here: they are closed first. No workspace notice.
  assert.deepEqual(h.calls, [`sizeOf ${target}`, `closeTreeUsers ${target} ${target}`, `applyDelete ${target}`]);
  assert.deepEqual(h.closedWhileExisting, [true]);
});

test("a delete that stops partway keeps the saved scan in step with what it removed and says why", async (t) => {
  const h = await harness(t);
  const target = join(h.root, "data", "foo");
  // The service user can't remove entries of a read-only folder, as with a root-owned one.
  await chmod(join(target, "nested"), 0o555);
  // Restored before the harness's cleanup removes the tree.
  const res = await del(h, { path: target, confirm: "foo" }).finally(() => chmod(join(target, "nested"), 0o755));
  assert.equal(res.statusCode, 400);
  assert.equal(res.json().code, "STORAGE_ERROR");
  assert.match(res.json().message, /^Deleted 4 B, then stopped: permission denied removing .*nested\/a\.txt\./);
  assert.equal(existsSync(join(target, "b.bin")), false);
  assert.ok(existsSync(join(target, "nested", "a.txt")));
  assert.deepEqual(h.calls, [
    `sizeOf ${target}`,
    `closeTreeUsers ${target} ${target}`,
    `removeAsRoot ${target}`,
    `applyPartialDelete ${target} gone=b.bin`
  ]);
});

test("a delete the service user lacks permission for is finished as root where the host allows it", async (t) => {
  const h = await harness(t, {
    // Stands in for `sudo rm -rf`: root is not stopped by the folder's mode.
    removeAsRoot: async (path) => {
      await chmod(join(path, "nested"), 0o755);
      await rm(path, { recursive: true });
      return { ok: true };
    }
  });
  const target = join(h.root, "data", "foo");
  await chmod(join(target, "nested"), 0o555);

  const res = await del(h, { path: target, confirm: "foo" });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.json(), { ok: true, freedBytes: 4096 });
  assert.equal(existsSync(target), false);
  assert.deepEqual(h.calls, [`sizeOf ${target}`, `closeTreeUsers ${target} ${target}`, `applyDelete ${target}`]);
});

test("delete inside the workspaces root closes what is rooted there first, then notifies", async (t) => {
  const h = await harness(t);
  const target = join(h.workspaces, "acme", "game");
  // Addressed through a symlink outside the workspaces root: judged (and closed) at its real place.
  await symlink(join(h.workspaces, "acme"), join(h.root, "data", "acme-link"));
  const raw = join(h.root, "data", "acme-link", "game");

  const res = await del(h, { path: raw });
  assert.equal(res.statusCode, 200, res.body);
  assert.equal(existsSync(target), false);
  assert.deepEqual(h.calls, [
    `sizeOf ${target}`,
    `closeTreeUsers ${target} ${raw}`,
    `notify ${join(h.workspaces, "acme")}`,
    `applyDelete ${target}`
  ]);
  assert.deepEqual(h.closedWhileExisting, [true]);
});

test("delete refuses protected paths, also through a symlinked parent", async (t) => {
  const h = await harness(t);
  await symlink(h.appdir, join(h.root, "data", "foo", "home"));
  for (const path of [join(h.appdir, ".ssh"), join(h.root, "data", "foo", "home", ".ssh"), h.workspaces]) {
    const res = await del(h, { path, confirm: ".ssh" });
    assert.equal(res.statusCode, 403, path);
    assert.equal(res.json().code, "STORAGE_FORBIDDEN");
    assert.ok(res.json().message);
  }
  assert.ok(existsSync(join(h.appdir, ".ssh", "id_ed25519")));
  assert.ok(existsSync(h.workspaces));
  assert.deepEqual(h.calls, []);

  assert.equal((await del(h, { path: join(h.root, "data", "gone"), confirm: "gone" })).json().code, "STORAGE_PATH_NOT_FOUND");
  assert.equal((await del(h, { path: "data/foo" })).json().code, "INVALID_REQUEST");
});

test("rename takes a plain name, never overwrites, and keeps the saved scan in step", async (t) => {
  const h = await harness(t);
  const source = join(h.root, "data", "foo", "nested");

  for (const newName of ["a/b", "..", "  ", "x\\y"]) {
    const res = await ren(h, { path: source, newName });
    assert.equal(res.statusCode, 400, newName);
    assert.equal(res.json().code, "INVALID_REQUEST");
  }
  const conflict = await ren(h, { path: source, newName: "b.bin" });
  assert.equal(conflict.statusCode, 409);
  assert.equal(conflict.json().code, "STORAGE_EXISTS");
  assert.ok(existsSync(source));
  assert.equal((await readFile(join(h.root, "data", "foo", "b.bin"))).length, 4);

  // rename(2) does nothing for two hard links of one file, so the other name is a conflict too.
  const linked = join(h.root, "data", "foo", "linked.bin");
  await link(join(h.root, "data", "foo", "b.bin"), linked);
  assert.equal((await ren(h, { path: linked, newName: "b.bin" })).json().code, "STORAGE_EXISTS");

  const forbidden = await ren(h, { path: join(h.appdir, ".ssh"), newName: "ssh-old" });
  assert.equal(forbidden.statusCode, 403);
  assert.ok(existsSync(join(h.appdir, ".ssh")));
  assert.deepEqual(h.calls, []);

  const ok = await ren(h, { path: source, newName: " renamed " });
  const target = join(h.root, "data", "foo", "renamed");
  assert.deepEqual(ok.json(), { ok: true, path: target });
  assert.equal(await readFile(join(target, "a.txt"), "utf8"), "alpha");
  assert.deepEqual(h.calls, [`notify ${join(h.root, "data", "foo")}`, `applyRename ${source} ${target}`]);
});

test("a rename that only changes the case goes through", async (t) => {
  const h = await harness(t);
  const dir = join(h.root, "data", "foo");
  // A disk that folds case finds the file itself under the new name.
  const res = await ren(h, { path: join(dir, "b.bin"), newName: "B.bin" });
  assert.deepEqual(res.json(), { ok: true, path: join(dir, "B.bin") });
  const names = await readdir(dir);
  assert.ok(names.includes("B.bin") && !names.includes("b.bin"), names.join());
});

test("download streams a file, zips a folder, and refuses secrets", async (t) => {
  const h = await harness(t);
  const file = await download(h, join(h.root, "data", "foo", "b.bin"));
  assert.equal(file.statusCode, 200);
  assert.deepEqual([...file.rawPayload], [0, 1, 2, 250]);
  assert.match(String(file.headers["content-disposition"]), /filename="b\.bin"/);

  for (const path of [join(h.appdir, ".ssh", "id_ed25519"), h.appdir]) {
    const res = await download(h, path);
    assert.equal(res.statusCode, 403, path);
    assert.equal(res.json().code, "STORAGE_FORBIDDEN");
  }
  // A link to a secret is judged by its target.
  await symlink(join(h.appdir, ".ssh", "id_ed25519"), join(h.root, "data", "foo", "key"));
  const viaLink = await download(h, join(h.root, "data", "foo", "key"));
  assert.equal(viaLink.statusCode, 403);
  assert.ok(!viaLink.body.includes("KEY"));

  // A file in the home that was never on a credential list, renamed or not, stays in the home.
  await mkdir(join(h.appdir, ".gnupg"));
  await writeFile(join(h.appdir, ".gnupg", "secring.gpg"), "GPG");
  assert.equal((await ren(h, { path: join(h.appdir, ".gnupg"), newName: "gnupg-old" })).statusCode, 200);
  const renamed = await download(h, join(h.appdir, "gnupg-old", "secring.gpg"));
  assert.equal(renamed.statusCode, 403);
  assert.ok(!renamed.body.includes("GPG"));

  if (!resolveZipTool()) return t.diagnostic("no zip tool on PATH: folder zip not exercised");
  const folder = await download(h, join(h.root, "data", "foo", "nested"));
  assert.equal(folder.statusCode, 200);
  assert.equal(folder.headers["content-type"], "application/zip");
  // bsdtar pads stdout to a block boundary; yauzl requires the ZIP end record at EOF.
  const data = folder.rawPayload;
  const end = data.lastIndexOf(Buffer.from("504b0506", "hex"));
  const zip: Buffer = end >= 0 ? data.subarray(0, end + 22 + data.readUInt16LE(end + 20)) : data;
  const names = await new Promise<string[]>((resolve, reject) => {
    yauzl.fromBuffer(zip, (error, archive) => {
      if (error) return reject(error);
      const seen: string[] = [];
      archive.on("entry", (entry: yauzl.Entry) => seen.push(entry.fileName));
      archive.once("error", reject);
      archive.once("end", () => resolve(seen));
    });
  });
  assert.ok(names.includes("nested/a.txt"), names.join(","));
});

test("a file download serves the byte range a media player asks for", async (t) => {
  const h = await harness(t);
  const url = `${storageRoutes.download}?path=${encodeURIComponent(join(h.root, "data", "foo", "b.bin"))}`;
  const ranged = (range: string) => h.inject({ method: "GET", url, headers: { range } });

  const middle = await ranged("bytes=1-2");
  assert.equal(middle.statusCode, 206);
  assert.equal(middle.headers["content-range"], "bytes 1-2/4");
  assert.deepEqual([...middle.rawPayload], [1, 2]);

  const tail = await ranged("bytes=-1");
  assert.equal(tail.statusCode, 206);
  assert.deepEqual([...tail.rawPayload], [250]);

  const past = await ranged("bytes=4-");
  assert.equal(past.statusCode, 416);
  assert.equal(past.headers["content-range"], "bytes */4");
});

test("a file download never sends more bytes than its stat size promised", async (t) => {
  const h = await harness(t);
  // procfs files stat as size 0 but read non-empty: the extreme of a file that grew after its stat.
  // (This harness's guard is rooted in a temp dir, so its kernel-tree rule doesn't cover the real /proc.)
  const res = await download(h, "/proc/self/status");
  assert.equal(res.statusCode, 200, res.body);
  assert.equal(res.headers["content-length"], "0");
  assert.equal(res.rawPayload.length, 0);
});

test("every action answers 501 off Linux", async (t) => {
  const h = await harness(t, { supported: false });
  const target = join(h.root, "data", "foo");
  const responses = [
    await del(h, { path: target, confirm: "foo" }),
    await ren(h, { path: target, newName: "bar" }),
    await download(h, target)
  ];
  for (const res of responses) {
    assert.equal(res.statusCode, 501);
    assert.equal(res.json().code, "STORAGE_UNSUPPORTED");
  }
  assert.ok(existsSync(target));
});
