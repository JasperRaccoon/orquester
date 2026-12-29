import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import type { EventEmitter } from "node:events";
import { existsSync } from "node:fs";
import { link, lstat, mkdir, mkdtemp, readFile, readdir, realpath, rm, symlink, truncate, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import test from "node:test";

import type {
  FsArchiveResponse,
  FsCapabilitiesResponse,
  FsFilesResponse,
  FsListResponse,
  FsParquetResponse,
  FsReadResponse,
  FsSearchResponse,
  FsUploadResponse
} from "@orquester/api";
import { hostToBoxPath } from "@orquester/api";
import yauzl from "yauzl";

import { onPath } from "../../../archive.ts";
import { localServer, testServer } from "../../../server-testing.ts";
import type { BoxProcess } from "../../contracts.ts";
import { boxDiskConnection, fakeBoxRegistry, type BoxDiskConnection } from "./test-box.ts";

// Every /api/fs route for a path inside a box project, through createServer (inject only,
// nothing listens). The project's host stub stays EMPTY: every file lives on the "box disk"
// (boxDiskConnection), so an answer can only have come through the box link.

const PARQUET_FIXTURE =
  "UEFSMRUAFdQBFdQBLBUyFQAVBhUGHAAAAAIAAAAyAQAAAAABAAAAAgAAAAMAAAAEAAAABQAAAAYAAAAHAAAACAAAAAkAAAAKAAAACwAAAAwAAAANAAAADgAAAA8AAAAQAAAAEQAAABIAAAATAAAAFAAAABUAAAAWAAAAFwAAABgAAAAVABWABBWABCwVMhUAFQYVBhwAAAACAAAAMgEGAAAAcm93LTAwBgAAAHJvdy0wMQYAAAByb3ctMDIGAAAAcm93LTAzBgAAAHJvdy0wNAYAAAByb3ctMDUGAAAAcm93LTA2BgAAAHJvdy0wNwYAAAByb3ctMDgGAAAAcm93LTA5BgAAAHJvdy0xMAYAAAByb3ctMTEGAAAAcm93LTEyBgAAAHJvdy0xMwYAAAByb3ctMTQGAAAAcm93LTE1BgAAAHJvdy0xNgYAAAByb3ctMTcGAAAAcm93LTE4BgAAAHJvdy0xOQYAAAByb3ctMjAGAAAAcm93LTIxBgAAAHJvdy0yMgYAAAByb3ctMjMGAAAAcm93LTI0FQAV1AEV1AEsFTIVABUGFQYcAAAAAgAAADIBGQAAABoAAAAbAAAAHAAAAB0AAAAeAAAAHwAAACAAAAAhAAAAIgAAACMAAAAkAAAAJQAAACYAAAAnAAAAKAAAACkAAAAqAAAAKwAAACwAAAAtAAAALgAAAC8AAAAwAAAAMQAAABUAFYAEFYAELBUyFQAVBhUGHAAAAAIAAAAyAQYAAAByb3ctMjUGAAAAcm93LTI2BgAAAHJvdy0yNwYAAAByb3ctMjgGAAAAcm93LTI5BgAAAHJvdy0zMAYAAAByb3ctMzEGAAAAcm93LTMyBgAAAHJvdy0zMwYAAAByb3ctMzQGAAAAcm93LTM1BgAAAHJvdy0zNgYAAAByb3ctMzcGAAAAcm93LTM4BgAAAHJvdy0zOQYAAAByb3ctNDAGAAAAcm93LTQxBgAAAHJvdy00MgYAAAByb3ctNDMGAAAAcm93LTQ0BgAAAHJvdy00NQYAAAByb3ctNDYGAAAAcm93LTQ3BgAAAHJvdy00OAYAAAByb3ctNDkVBBk8NQAYBnNjaGVtYRUEABUCJQIYAmlkABUMJQIYBG5hbWUlAEwcAAAAFmQZLBksJgAcFQIZJQYAGRgCaWQVABYyFv4BFv4BJghJHBUAFQAVAgA8KQYZJgAyAAAAJgAcFQwZJQYAGRgEbmFtZRUAFjIWqgQWqgQmhgJJHBUAFQAVAgA8FqwCGQYZJgAyAAAAFqgGFjImCBaoBgAZLCYAHBUCGSUGABkYAmlkFQAWMhb+ARb+ASawBkkcFQAVABUCADwpBhkmADIAAAAmABwVDBklBgAZGARuYW1lFQAWMhaqBBaqBCauCEkcFQAVABUCADwWrAIZBhkmADIAAAAWqAYWMiawBhaoBgAoIHBhcnF1ZXQtY3BwLWFycm93IHZlcnNpb24gMjUuMC4wGSwcAAAcAAAANgEAAFBBUjE=";

const rgAvailable = onPath("rg");
const gitAvailable = onPath("git");

interface Harness {
  root: string;
  workspacesDir: string;
  /** The box project's host path (an empty stub on the host). */
  projectPath: string;
  connection: BoxDiskConnection;
  registry: ReturnType<typeof fakeBoxRegistry>;
  closed: string[];
  inject: ReturnType<typeof testServer>["inject"];
  /** Write a file in the box project (relative path). */
  put(rel: string, content: string | Buffer): Promise<string>;
  /** Read a file from the box project (relative path). */
  get(rel: string): Promise<Buffer>;
  /** The local path of a box project file (relative path). */
  local(rel?: string): string;
}

async function harness(t: test.TestContext, options: { windows?: boolean; env?: Record<string, string> } = {}): Promise<Harness> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "orq-boxfs-")));
  const workspacesDir = join(root, "workspaces");
  const projectPath = join(workspacesDir, "acme", "engine");
  await mkdir(projectPath, { recursive: true });
  const disk = join(root, "box-disk");
  await mkdir(disk);
  const map = options.windows ? ({ kind: "windows-prefix", prefix: "C:\\orq" } as const) : ({ kind: "identity" } as const);
  const connection = boxDiskConnection({
    disk,
    windows: options.windows,
    ...(options.env ? { env: options.env } : {}),
    argRoots: [hostToBoxPath(map, projectPath)]
  });
  const boxProject = connection.local(hostToBoxPath(map, projectPath));
  await mkdir(boxProject, { recursive: true });
  const registry = fakeBoxRegistry({ projectPath, connection });
  const closed: string[] = [];
  const app = testServer(workspacesDir, {
    boxRegistry: registry,
    sessions: { closeByProjectPrefix: (path: string) => closed.push(path) },
    browsers: { closeForProject: async () => undefined },
    desktops: { closeForProject: async () => undefined }
  }, "local");
  t.after(async () => {
    await app.close();
    await rm(root, { recursive: true, force: true });
  });
  const local = (rel = ""): string => (rel ? join(boxProject, ...rel.split("/")) : boxProject);
  return {
    root,
    workspacesDir,
    projectPath,
    connection,
    registry,
    closed,
    inject: app.inject.bind(app),
    local,
    async put(rel, content) {
      await mkdir(join(local(rel), ".."), { recursive: true });
      await writeFile(local(rel), content);
      return join(projectPath, ...rel.split("/"));
    },
    get: (rel) => readFile(local(rel))
  };
}

const q = (path: string): string => encodeURIComponent(path);

async function hostStubIsEmpty(h: Harness): Promise<void> {
  assert.deepEqual(await readdir(h.projectPath), [], "the host stub of the box project stays empty");
}

/** A PATH directory holding links to the named tools only. */
async function pathWith(t: test.TestContext, tools: string[]): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "orq-boxfs-path-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  for (const tool of tools) {
    const binary = (process.env.PATH ?? "")
      .split(delimiter)
      .map((entry) => join(entry, tool))
      .find((candidate) => existsSync(candidate));
    if (binary) await symlink(binary, join(dir, tool));
  }
  return dir;
}

// --- list, read, raw ------------------------------------------------------------

test("GET /api/fs lists a box directory with host paths", async (t) => {
  const h = await harness(t);
  await h.put("src/main.ts", "export {};\n");
  await h.put("README.md", "# hi\n");
  const res = await h.inject({ method: "GET", url: `/api/fs?path=${q(h.projectPath)}` });
  assert.equal(res.statusCode, 200, res.body);
  const body = res.json() as FsListResponse;
  assert.equal(body.path, h.projectPath);
  assert.equal(body.parent, join(h.workspacesDir, "acme"));
  assert.deepEqual(
    body.entries.map((entry) => [entry.name, entry.kind, entry.path, entry.size]),
    [
      ["src", "dir", join(h.projectPath, "src"), 0],
      ["README.md", "file", join(h.projectPath, "README.md"), 5]
    ]
  );
  assert.ok(h.connection.calls.some((call) => call.method === "fs.readdir"), "listed through the box");
  await hostStubIsEmpty(h);
});

test("GET /api/fs lists a link to a folder inside the sandbox as a folder, under the path that was asked for", async (t) => {
  const h = await harness(t);
  await mkdir(h.connection.local("/etc"), { recursive: true });
  const host = join(h.workspacesDir, "acme", "host");
  await mkdir(join(h.root, "outside"));
  for (const [name, project, local, outside] of [
    ["box", h.projectPath, h.local(), h.connection.local("/etc")],
    ["host", host, host, join(h.root, "outside")]
  ]) {
    await mkdir(join(local, "releases", "42"), { recursive: true });
    await writeFile(join(local, "releases", "42", "a.txt"), "12345");
    await symlink("releases/42", join(local, "current"));
    await symlink("..", join(local, "releases", "42", "up"));
    await symlink("releases/42/a.txt", join(local, "latest.txt"));
    await symlink("nowhere", join(local, "dangling"));
    await symlink(outside, join(local, "out"));
    const list = async (path: string) => {
      const res = await h.inject({ method: "GET", url: `/api/fs?path=${q(path)}` });
      assert.equal(res.statusCode, 200, res.body);
      return res.json() as FsListResponse;
    };
    const rows = (await list(project)).entries;
    assert.deepEqual(rows.map((entry) => [entry.name, entry.kind, entry.link]), [
      ["current", "dir", true],
      ["releases", "dir", undefined],
      ["dangling", "file", true],
      ["latest.txt", "file", true],
      ["out", "file", true]
    ], name);
    assert.deepEqual(rows.filter((entry) => entry.name !== "out").map((entry) => entry.size), [0, 0, 0, 5], name);
    const linked = await list(join(project, "current"));
    assert.deepEqual([linked.path, linked.parent], [join(project, "current"), project], name);
    // `up` leads back above itself: a new path at each level, so a tree of open folders ends.
    assert.deepEqual(linked.entries.map((entry) => [entry.path, entry.kind]), [
      [join(project, "current", "up"), "dir"],
      [join(project, "current", "a.txt"), "file"]
    ], name);
  }
});

test("GET /api/fs/read caps at 1 MB and reports the full size", async (t) => {
  const h = await harness(t);
  const big = Buffer.alloc(1024 * 1024 + 4096, "a");
  const path = await h.put("big.txt", big);
  const res = await h.inject({ method: "GET", url: `/api/fs/read?path=${q(path)}` });
  assert.equal(res.statusCode, 200, res.body);
  const body = res.json() as FsReadResponse;
  assert.equal(body.path, path);
  assert.equal(body.size, big.length);
  assert.equal(body.truncated, true);
  assert.equal(body.content.length, 1024 * 1024);

  const small = await h.put("small.txt", "héllo\n");
  const smallRes = (await h.inject({ method: "GET", url: `/api/fs/read?p=${Buffer.from(small).toString("base64url")}` })).json() as FsReadResponse;
  assert.deepEqual(smallRes, { path: small, content: "héllo\n", size: 7, truncated: false });
});

test("GET /api/fs/raw returns the bytes and refuses a file over the preview cap", async (t) => {
  const h = await harness(t);
  const bytes = randomBytes(64 * 1024);
  const path = await h.put("blob.bin", bytes);
  const res = await h.inject({ method: "GET", url: `/api/fs/raw?path=${q(path)}` });
  assert.equal(res.statusCode, 200);
  assert.equal(res.headers["content-type"], "application/octet-stream");
  assert.deepEqual(res.rawPayload, bytes);

  // A sparse 101 MB file: refused from its size alone.
  const huge = await h.put("huge.bin", "");
  await truncate(h.local("huge.bin"), 101 * 1024 * 1024);
  const tooLarge = await h.inject({ method: "GET", url: `/api/fs/raw?path=${q(huge)}` });
  assert.equal(tooLarge.statusCode, 413);
  assert.equal(tooLarge.json().code, "FS_TOO_LARGE");

  const dir = await h.inject({ method: "GET", url: `/api/fs/raw?path=${q(h.projectPath)}` });
  assert.equal(dir.statusCode, 400);
  assert.equal(dir.json().message, "Not a file.");
});

// --- quick-open and search --------------------------------------------------------

async function gitFixture(h: Harness): Promise<void> {
  await h.put(".gitignore", "build/\n");
  await h.put("src/app.ts", "const needle = 1;\nconst NEEDLE = 2;\n");
  await h.put("src/util/helpers.ts", "export const needleHelper = () => 'needle';\n");
  await h.put("docs/guide.md", "The needle is here.\n");
  await h.put("build/out.js", "needle in build output\n");
  await h.put("node_modules/dep/index.js", "needle in a dependency\n");
  execFileSync("git", ["init", "-q"], { cwd: h.local() });
  execFileSync("git", ["add", "."], { cwd: h.local() });
}

test("GET /api/fs/files lists in the box (rg, then git ls-files, then a walk) with the same result", { skip: !gitAvailable }, async (t) => {
  const expected = [".gitignore", "docs/guide.md", "src/app.ts", "src/util/helpers.ts"];
  const variants: Array<{ name: string; tools: string[] | null; skip?: boolean }> = [
    { name: "rg", tools: null, skip: !rgAvailable },
    { name: "git", tools: ["git"] }
  ];
  for (const variant of variants) {
    if (variant.skip) continue;
    const env = variant.tools ? { PATH: await pathWith(t, variant.tools) } : undefined;
    const h = await harness(t, env ? { env } : {});
    await gitFixture(h);
    const res = await h.inject({ method: "GET", url: `/api/fs/files?path=${q(h.projectPath)}` });
    assert.equal(res.statusCode, 200, res.body);
    const body = res.json() as FsFilesResponse;
    assert.equal(body.root, h.projectPath, variant.name);
    assert.deepEqual(
      body.files.map((file) => file.path),
      expected,
      variant.name
    );
    assert.equal(body.files.find((file) => file.path === "src/app.ts")?.size, 36, variant.name);
    const ran = h.connection.execs.map((exec) => exec.command);
    assert.ok(ran.includes(variant.name), `${variant.name} ran in the box (${ran.join(", ")})`);
    await hostStubIsEmpty(h);
  }

  // No rg, no git: a walk over fs.readdir. Ignored files are listed (nothing knows the rules), skip dirs are not.
  const walk = await harness(t, { env: { PATH: await pathWith(t, []) } });
  await gitFixture(walk);
  const res = await walk.inject({ method: "GET", url: `/api/fs/files?path=${q(walk.projectPath)}` });
  assert.equal(res.statusCode, 200, res.body);
  assert.deepEqual(
    (res.json() as FsFilesResponse).files.map((file) => file.path),
    [".gitignore", "build/out.js", "docs/guide.md", "src/app.ts", "src/util/helpers.ts"]
  );
});

test("GET /api/fs/search searches in the box: literal, regex, globs, and without rg", { skip: !gitAvailable }, async (t) => {
  const h = await harness(t);
  await gitFixture(h);
  const search = async (h2: Harness, params: string): Promise<{ status: number; body: FsSearchResponse & { code?: string } }> => {
    const res = await h2.inject({ method: "GET", url: `/api/fs/search?path=${q(h2.projectPath)}&${params}` });
    return { status: res.statusCode, body: res.json() };
  };
  const summary = (body: FsSearchResponse): Array<[string, number[]]> =>
    body.files.map((file) => [file.path, file.matches.map((match) => match.line)]);

  if (rgAvailable) {
    const literal = await search(h, "q=needle");
    assert.equal(literal.status, 200);
    assert.equal(literal.body.tool, "rg");
    assert.deepEqual(summary(literal.body), [
      ["docs/guide.md", [1]],
      ["src/app.ts", [1, 2]],
      ["src/util/helpers.ts", [1, 1]]
    ]);
    assert.equal(literal.body.files.find((file) => file.path === "src/app.ts")?.size, 36);

    const regex = await search(h, `q=${q("NEEDLE\\s*=")}&regex=1&caseSensitive=1`);
    assert.equal(regex.status, 200);
    assert.deepEqual(summary(regex.body), [["src/app.ts", [2]]]);

    const globbed = await search(h, `q=needle&include=${q("src/**")}&exclude=${q("**/util/**")}`);
    assert.deepEqual(summary(globbed.body), [["src/app.ts", [1, 2]]]);

    const badRegex = await search(h, `q=${q("(unclosed")}&regex=1`);
    assert.equal(badRegex.status, 400);
  }

  // Without rg: git grep pre-filters, the node engine reads only those files over the link.
  const gitOnly = await harness(t, { env: { PATH: await pathWith(t, ["git"]) } });
  await gitFixture(gitOnly);
  const viaGit = await search(gitOnly, "q=needle");
  assert.equal(viaGit.status, 200);
  assert.equal(viaGit.body.tool, "node");
  assert.deepEqual(summary(viaGit.body), [
    ["docs/guide.md", [1]],
    ["src/app.ts", [1, 2]],
    ["src/util/helpers.ts", [1, 1]]
  ]);
  assert.ok(gitOnly.connection.execs.some((exec) => exec.command === "git" && exec.args[0] === "grep"), "git grep ran in the box");
  const regexWithoutRg = await search(gitOnly, "q=needle&regex=1");
  assert.equal(regexWithoutRg.status, 400);
  assert.equal(regexWithoutRg.body.code, "REGEX_UNSUPPORTED");

  // Neither: a walk, same matches (the ignored build output is searched only with includeIgnored on the host too).
  const bare = await harness(t, { env: { PATH: await pathWith(t, []) } });
  await gitFixture(bare);
  const viaWalk = await search(bare, "q=needle&caseSensitive=1");
  assert.equal(viaWalk.status, 200);
  assert.deepEqual(summary(viaWalk.body), [
    ["build/out.js", [1]],
    ["docs/guide.md", [1]],
    ["src/app.ts", [1]],
    ["src/util/helpers.ts", [1, 1]]
  ]);
});

// --- write, create, rename, delete --------------------------------------------------

test("write, create, rename and delete act in the box", async (t) => {
  const h = await harness(t);
  const script = await h.put("run.sh", "#!/bin/sh\necho old\n");
  execFileSync("chmod", ["755", h.local("run.sh")]);

  const write = await h.inject({ method: "PUT", url: "/api/fs/write", payload: { path: script, content: "#!/bin/sh\necho new\n" } });
  assert.equal(write.statusCode, 200, write.body);
  assert.equal((await h.get("run.sh")).toString(), "#!/bin/sh\necho new\n");
  assert.equal((await lstat(h.local("run.sh"))).mode & 0o777, 0o755, "the file keeps its mode");

  const dir = await h.inject({ method: "POST", url: "/api/fs/create", payload: { path: join(h.projectPath, "a/b"), kind: "dir" } });
  assert.equal(dir.statusCode, 200, dir.body);
  assert.ok((await lstat(h.local("a/b"))).isDirectory());
  const file = await h.inject({ method: "POST", url: "/api/fs/create", payload: { path: join(h.projectPath, "a/b/new.txt"), kind: "file" } });
  assert.equal(file.statusCode, 200, file.body);
  assert.equal((await h.get("a/b/new.txt")).length, 0);
  const again = await h.inject({ method: "POST", url: "/api/fs/create", payload: { path: join(h.projectPath, "a/b/new.txt"), kind: "file" } });
  assert.equal(again.statusCode, 400);
  assert.match(again.json().message, /EEXIST/);

  await h.put("taken.txt", "occupied");
  const conflict = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: script, newName: "taken.txt" } });
  assert.equal(conflict.statusCode, 409);
  assert.equal(conflict.json().code, "FS_EXISTS");
  const renamed = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: script, newName: "start.sh" } });
  assert.equal(renamed.statusCode, 200, renamed.body);
  assert.ok(existsSync(h.local("start.sh")) && !existsSync(h.local("run.sh")));
  const badName = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: script, newName: "../x" } });
  assert.equal(badName.statusCode, 400);
  const rootRename = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: h.projectPath, newName: "other" } });
  assert.equal(rootRename.statusCode, 400);

  const removed = await h.inject({ method: "DELETE", url: `/api/fs?path=${q(join(h.projectPath, "a"))}` });
  assert.equal(removed.statusCode, 200, removed.body);
  assert.ok(!existsSync(h.local("a")));
  assert.deepEqual(new Set(h.closed), new Set([join(h.projectPath, "a")]), "sessions under the deleted tree are closed");
  const rootDelete = await h.inject({ method: "DELETE", url: `/api/fs?path=${q(h.projectPath)}` });
  assert.equal(rootDelete.statusCode, 400);
  assert.ok(existsSync(h.local()), "the box project's folder is never deleted through the file browser");
  await hostStubIsEmpty(h);
});

test("a path that is no string names no file, with boxes on or off", async (t) => {
  const boxed = await harness(t);
  const plain = (await localServer(t)).app;
  const cases: Array<{ method: "GET" | "PUT" | "POST" | "DELETE"; url: string; payload?: object; message: string }> = [
    ...[5, ["a"], { a: 1 }].flatMap((path): typeof cases => [
      { method: "PUT", url: "/api/fs/write", payload: { path, content: "" }, message: "path required." },
      { method: "POST", url: "/api/fs/create", payload: { path, kind: "dir" }, message: "path required." },
      { method: "POST", url: "/api/fs/rename", payload: { path, newName: "b" }, message: "path required." }
    ]),
    { method: "GET", url: "/api/fs?path=a&path=b", message: "path required." },
    { method: "GET", url: "/api/fs/search?path=a&path=b&q=x", message: "path and q required." },
    { method: "DELETE", url: "/api/fs?path=a&path=b", message: "path required." },
    { method: "POST", url: "/api/fs/upload?destDir=a&relativePath=b&relativePath=c", message: "destDir and relativePath required." },
    { method: "POST", url: "/api/fs/upload?destDir=a&destDir=b&relativePath=c", message: "destDir and relativePath required." }
  ];
  for (const { message, ...request } of cases) {
    for (const app of [boxed, plain]) {
      const res = await app.inject(request);
      assert.deepEqual([res.statusCode, res.json()], [400, { code: "INVALID_REQUEST", message }], `${request.method} ${request.url}`);
    }
  }
});

test("a rename onto another hard link of the same file is refused, in the box and on the host", async (t) => {
  const h = await harness(t);
  const host = join(h.workspacesDir, "acme", "host");
  await mkdir(host, { recursive: true });
  for (const [dir, path] of [
    [h.local(), h.projectPath],
    [host, host]
  ] as const) {
    await writeFile(join(dir, "a.bin"), "same");
    await link(join(dir, "a.bin"), join(dir, "b.bin"));
    const res = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: join(path, "a.bin"), newName: "b.bin" } });
    assert.equal(res.statusCode, 409, res.body);
    assert.equal(res.json().code, "FS_EXISTS");
  }
});

test("a rename that only changes the case goes through, in the box and on the host", async (t) => {
  const h = await harness(t);
  const host = join(h.workspacesDir, "acme", "host");
  await mkdir(host, { recursive: true });
  for (const [dir, path] of [
    [h.local(), h.projectPath],
    [host, host]
  ] as const) {
    await writeFile(join(dir, "a.bin"), "same");
    // A disk that folds case finds the file itself under the new name.
    const res = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: join(path, "a.bin"), newName: "A.bin" } });
    assert.equal(res.statusCode, 200, res.body);
    assert.deepEqual(await readdir(dir), ["A.bin"]);
  }
});

test("deleting a symlink removes the link, never what it points to", async (t) => {
  const h = await harness(t);
  await h.put("releases/v2/a.txt", "kept");
  await symlink("releases/v2", h.local("latest"));
  const inBox = await h.inject({ method: "DELETE", url: `/api/fs?path=${q(join(h.projectPath, "latest"))}` });
  assert.equal(inBox.statusCode, 200, inBox.body);
  assert.equal((await h.get("releases/v2/a.txt")).toString(), "kept");
  assert.deepEqual(await readdir(h.local()), ["releases"]);
  assert.deepEqual(new Set(h.closed), new Set([join(h.projectPath, "latest")]), "sessions in the target stay open");

  const host = join(h.workspacesDir, "acme", "host");
  await mkdir(join(host, "releases", "v2"), { recursive: true });
  await writeFile(join(host, "releases", "v2", "a.txt"), "kept");
  await symlink("releases/v2", join(host, "latest"));
  const onHost = await h.inject({ method: "DELETE", url: `/api/fs?path=${q(join(host, "latest"))}` });
  assert.equal(onHost.statusCode, 200, onHost.body);
  assert.equal(await readFile(join(host, "releases", "v2", "a.txt"), "utf8"), "kept");
  assert.deepEqual(await readdir(host), ["releases"]);
  const root = await h.inject({ method: "DELETE", url: `/api/fs?path=${q(h.workspacesDir)}` });
  assert.equal(root.statusCode, 400);
  assert.ok(existsSync(host), "the workspaces root is never deleted");
});

// --- upload, download ----------------------------------------------------------------

test("POST /api/fs/upload streams a multi-MB body into the box, with conflicts", async (t) => {
  const h = await harness(t);
  const bytes = randomBytes(6 * 1024 * 1024 + 123);
  const upload = (relativePath: string, onConflict?: string, payload: Buffer = bytes) =>
    h.inject({
      method: "POST",
      url: `/api/fs/upload?destDir=${q(h.projectPath)}&relativePath=${q(relativePath)}${onConflict ? `&onConflict=${onConflict}` : ""}`,
      headers: { "content-type": "application/octet-stream" },
      payload
    });
  const first = await upload("assets/data.bin");
  assert.equal(first.statusCode, 200, first.body);
  assert.deepEqual(first.json(), { path: join(h.projectPath, "assets", "data.bin"), name: "data.bin", size: bytes.length });
  assert.ok((await h.get("assets/data.bin")).equals(bytes));

  const conflict = (await upload("assets/data.bin", undefined, Buffer.from("conflict"))).json() as FsUploadResponse;
  assert.equal(conflict.conflict, true);
  assert.equal(conflict.conflictKind, "file");
  const kept = (await upload("assets/data.bin", "rename", Buffer.from("second"))).json() as FsUploadResponse;
  assert.equal(kept.path, join(h.projectPath, "assets", "data (1).bin"));
  assert.equal((await h.get("assets/data (1).bin")).toString(), "second");
  const replaced = await upload("assets/data.bin", "overwrite", Buffer.from("third"));
  assert.equal(replaced.statusCode, 200);
  assert.equal((await h.get("assets/data.bin")).toString(), "third");
  const dirClash = (await upload("assets", "error", Buffer.from("x"))).json() as FsUploadResponse;
  assert.equal(dirClash.conflictKind, "dir");
  const parentClash = (await upload("assets/data.bin/inner.bin", "rename", Buffer.from("x"))).json() as FsUploadResponse;
  assert.equal(parentClash.conflictKind, "parent");

  const invalid = await upload("../escape.bin", undefined, Buffer.from("invalid"));
  assert.equal(invalid.statusCode, 400);
  // No temp files left behind.
  assert.deepEqual((await readdir(h.local("assets"))).sort(), ["data (1).bin", "data.bin"]);
  assert.deepEqual((await readdir(h.local())).filter((name) => name.startsWith(".orq-upload-")), []);
  await hostStubIsEmpty(h);
});

test("an upload or a create never replaces an entry that appeared meanwhile", async (t) => {
  const h = await harness(t);
  const request = h.connection.request.bind(h.connection);
  let rival: string | null = null;
  h.connection.request = (async (method: string, params: unknown, options?: unknown) => {
    // The rival's file lands after every check, right before the rename.
    if (method === "fs.rename" && rival !== null) {
      await h.put(rival, "rival");
      rival = null;
    }
    return (request as (m: string, p: unknown, o?: unknown) => Promise<unknown>)(method, params, options);
  }) as typeof h.connection.request;
  const upload = async (onConflict: string): Promise<FsUploadResponse> => {
    const res = await h.inject({
      method: "POST",
      url: `/api/fs/upload?destDir=${q(h.projectPath)}&relativePath=data.csv&onConflict=${onConflict}`,
      headers: { "content-type": "application/octet-stream" },
      payload: Buffer.from("mine")
    });
    assert.equal(res.statusCode, 200, res.body);
    return res.json();
  };

  rival = "data.csv";
  assert.deepEqual(await upload("error"), { path: "", name: "data.csv", size: 0, conflict: true, conflictKind: "file" });
  rival = "data (1).csv";
  assert.equal((await upload("rename")).path, join(h.projectPath, "data (2).csv"));
  rival = "new.txt";
  const created = await h.inject({ method: "POST", url: "/api/fs/create", payload: { path: join(h.projectPath, "new.txt"), kind: "file" } });
  assert.equal(created.statusCode, 400);
  assert.match(created.json().message, /EEXIST/);

  for (const name of ["data.csv", "data (1).csv", "new.txt"]) assert.equal((await h.get(name)).toString(), "rival", name);
  assert.equal((await h.get("data (2).csv")).toString(), "mine");
  assert.deepEqual((await readdir(h.local())).sort(), ["data (1).csv", "data (2).csv", "data.csv", "new.txt"], "no temp files left behind");
});

test("GET /api/fs/download streams a file and zips a folder in the box", async (t) => {
  const h = await harness(t);
  const bytes = randomBytes(300 * 1024);
  const path = await h.put("pkg/lib.bin", bytes);
  await h.put("pkg/notes/readme.txt", "notes\n");
  const file = await h.inject({ method: "GET", url: `/api/fs/download?path=${q(path)}` });
  assert.equal(file.statusCode, 200);
  assert.equal(file.headers["content-length"], String(bytes.length));
  assert.match(String(file.headers["content-disposition"]), /filename="lib.bin"/);
  assert.deepEqual(file.rawPayload, bytes);

  const ranged = await h.inject({ method: "GET", url: `/api/fs/download?path=${q(path)}`, headers: { range: "bytes=1000-1999" } });
  assert.equal(ranged.statusCode, 206);
  assert.equal(ranged.headers["content-range"], `bytes 1000-1999/${bytes.length}`);
  assert.deepEqual(ranged.rawPayload, bytes.subarray(1000, 2000));

  const missing = await h.inject({ method: "GET", url: `/api/fs/download?path=${q(join(h.projectPath, "nope"))}` });
  assert.equal(missing.statusCode, 404);

  const caps = (await h.inject({ method: "GET", url: `/api/fs/capabilities?path=${q(h.projectPath)}` })).json() as FsCapabilitiesResponse;
  if (!caps.folderZip) return;
  const folder = await h.inject({ method: "GET", url: `/api/fs/download?path=${q(join(h.projectPath, "pkg"))}` });
  assert.equal(folder.statusCode, 200);
  assert.equal(folder.headers["content-type"], "application/zip");
  // bsdtar pads stdout to a block boundary; yauzl requires the ZIP end record at EOF.
  const data = folder.rawPayload;
  const end = data.lastIndexOf(Buffer.from("504b0506", "hex"));
  const length = end >= 0 && end + 22 <= data.length ? end + 22 + data.readUInt16LE(end + 20) : data.length;
  const zip = data.subarray(length).every((byte) => byte === 0) ? data.subarray(0, length) : data;
  const listing = await new Promise<string[]>((resolve, reject) => {
    yauzl.fromBuffer(zip, (error, archive) => {
      if (error) return reject(error);
      const names: string[] = [];
      archive.on("entry", (entry: yauzl.Entry) => names.push(entry.fileName));
      archive.once("error", reject);
      archive.once("end", () => resolve(names));
    });
  });
  assert.ok(listing.includes("pkg/lib.bin"));
  assert.ok(listing.includes("pkg/notes/readme.txt"));
});

test("GET /api/fs/download: a box zip tool that fails after its last byte fails the transfer", async (t) => {
  const path = await pathWith(t, ["sleep"]);
  await writeFile(join(path, "bsdtar"), "#!/bin/sh\nprintf PK\nexec 1>&-\nsleep 0.2\nexit 1\n", { mode: 0o755 });
  const h = await harness(t, { env: { PATH: path } });
  await h.put("pkg/a.txt", "a");
  await assert.rejects(h.inject({ method: "GET", url: `/api/fs/download?path=${q(join(h.projectPath, "pkg"))}` }));
});

test("GET /api/fs/download: the box's zip tool is killed for a client that left before it started", { skip: !onPath("sleep") }, async (t) => {
  const path = await pathWith(t, ["sleep"]);
  await writeFile(join(path, "bsdtar"), "#!/bin/sh\nexec sleep 1\n", { mode: 0o755 });
  const h = await harness(t, { env: { PATH: path } });
  await h.put("pkg/a.txt", "a");
  const client = new AbortController();
  const request = h.connection.request.bind(h.connection);
  h.connection.request = ((method, params, options) => {
    if (method === "fs.stat") client.abort();
    return request(method, params, options);
  }) as typeof h.connection.request;
  const exec = h.connection.exec.bind(h.connection);
  const child = await new Promise<BoxProcess>((resolve) => {
    h.connection.exec = (options) => {
      const child = exec(options);
      if (options.args?.includes("./pkg")) child.on("exit", () => resolve(child));
      return child;
    };
    h.inject({ method: "GET", url: `/api/fs/download?path=${q(join(h.projectPath, "pkg"))}`, signal: client.signal }).catch(() => undefined);
  });
  assert.equal(child.killed, true);
  // A process whose channel did not open before the link was lost reports it so: unheard, it would end the daemon.
  assert.ok((child as unknown as EventEmitter).emit("error", new Error("The box's link is gone.")));
});

// --- archive, parquet, capabilities -----------------------------------------------------

test("GET /api/fs/archive lists an archive with the box's tool", { skip: !onPath("zip") }, async (t) => {
  const h = await harness(t);
  await h.put("pack/one.txt", "1");
  await h.put("pack/two/three.txt", "3");
  execFileSync("zip", ["-r", "-q", "pack.zip", "pack"], { cwd: h.local() });
  const res = await h.inject({ method: "GET", url: `/api/fs/archive?path=${q(join(h.projectPath, "pack.zip"))}` });
  assert.equal(res.statusCode, 200, res.body);
  const body = res.json() as FsArchiveResponse;
  assert.equal(body.supported, true, body.reason);
  const names = body.entries.map((entry) => entry.name.replace(/\\/g, "/").replace(/\/$/, ""));
  for (const name of ["pack/one.txt", "pack/two/three.txt"]) assert.ok(names.includes(name), `${name} in ${names.join(", ")}`);
  assert.ok(h.connection.execs.some((exec) => exec.args.includes(join(h.projectPath, "pack.zip"))), "the box's tool read the archive");

  const none = await harness(t, { env: { PATH: await pathWith(t, []) } });
  await none.put("x.zip", "not really");
  const unsupported = (await none.inject({ method: "GET", url: `/api/fs/archive?path=${q(join(none.projectPath, "x.zip"))}` })).json() as FsArchiveResponse;
  assert.equal(unsupported.supported, false);
  assert.match(unsupported.reason ?? "", /box/);
});

test("GET /api/fs/archive lists the files in a compressed tar, not the tar 7-Zip sees", { skip: !onPath("tar") || !onPath("gzip") }, async (t) => {
  // A box with 7-Zip and GNU tar, as a provisioned one has: no bsdtar.
  const path = await pathWith(t, ["tar", "gzip"]);
  await writeFile(join(path, "7z"), "#!/bin/sh\nprintf 'Path = pack.tar\\nSize = 10240\\n'\n", { mode: 0o755 });
  const h = await harness(t, { env: { PATH: path } });
  await h.put("pack/a file.txt", "abc");
  execFileSync("tar", ["-czf", "pack.tar.gz", "pack"], { cwd: h.local() });
  const body = (await h.inject({ method: "GET", url: `/api/fs/archive?path=${q(join(h.projectPath, "pack.tar.gz"))}` })).json() as FsArchiveResponse;
  assert.deepEqual(body.entries, [{ name: "pack/", size: 0, dir: true }, { name: "pack/a file.txt", size: 3, dir: false }], body.reason);
});

test("GET /api/fs/archive lists non-ASCII names in a box without a UTF-8 locale", { skip: !onPath("bsdtar") || !onPath("tar") || !onPath("gzip") }, async (t) => {
  const locale = process.env.LC_ALL;
  t.after(() => {
    if (locale === undefined) delete process.env.LC_ALL;
    else process.env.LC_ALL = locale;
  });
  process.env.LC_ALL = "C";
  const h = await harness(t, { env: { PATH: await pathWith(t, ["bsdtar", "gzip"]) } });
  await h.put("é.txt", "abc");
  execFileSync("tar", ["--format=pax", "-czf", "pack.tgz", "é.txt"], { cwd: h.local() });
  const body = (await h.inject({ method: "GET", url: `/api/fs/archive?path=${q(join(h.projectPath, "pack.tgz"))}` })).json() as FsArchiveResponse;
  assert.deepEqual(body.entries, [{ name: "é.txt", size: 3, dir: false }], body.reason);
});

test("GET /api/fs/parquet reads a window through ranged box reads", async (t) => {
  const h = await harness(t);
  const path = await h.put("data/table.parquet", Buffer.from(PARQUET_FIXTURE, "base64"));
  const res = await h.inject({ method: "GET", url: `/api/fs/parquet?path=${q(path)}&offset=20&limit=10` });
  assert.equal(res.statusCode, 200, res.body);
  const body = res.json() as FsParquetResponse;
  assert.equal(body.supported, true, body.reason);
  assert.equal(body.rowCount, 50);
  assert.deepEqual(body.columns.map((column) => column.name), ["id", "name"]);
  assert.equal(body.offset, 20);
  assert.deepEqual(body.rows[0], [20, "row-20"]);
  assert.deepEqual(body.rows[9], [29, "row-29"]);

  const sorted = (await h.inject({ method: "GET", url: `/api/fs/parquet?path=${q(path)}&offset=0&limit=2&orderBy=id&desc=1` })).json() as FsParquetResponse;
  assert.deepEqual(sorted.rows, [[49, "row-49"], [48, "row-48"]]);
  const unknownColumn = await h.inject({ method: "GET", url: `/api/fs/parquet?path=${q(path)}&orderBy=nope` });
  assert.equal(unknownColumn.statusCode, 400);
});

test("GET /api/fs/capabilities answers for the box with ?path and for the host without", async (t) => {
  const h = await harness(t, { env: { PATH: await pathWith(t, ["git"]) } });
  const box = (await h.inject({ method: "GET", url: `/api/fs/capabilities?path=${q(h.projectPath)}` })).json() as FsCapabilitiesResponse;
  assert.deepEqual(box, { folderZip: false, zipTool: null, archiveTool: null, regexSearch: false });
  const host = (await h.inject({ method: "GET", url: "/api/fs/capabilities" })).json() as FsCapabilitiesResponse;
  assert.equal("regexSearch" in host, false, "the host answer is unchanged");
});

// --- containment, readiness --------------------------------------------------------------

test("containment: `..` and symlinks out of the box project are refused", async (t) => {
  const h = await harness(t);
  // A file elsewhere in the box, and one outside the box entirely.
  await mkdir(h.connection.local("/etc"), { recursive: true });
  await writeFile(h.connection.local("/etc/secret"), "box secret");
  await symlink("/etc", h.local("box-etc"));
  await symlink(h.connection.local("/etc"), h.local("disk-etc"));
  await symlink(join(h.root, "outside"), h.local("host-out"));
  await mkdir(join(h.root, "outside"));
  await writeFile(join(h.root, "outside", "secret"), "host secret");

  for (const path of [
    join(h.projectPath, "box-etc", "secret"),
    join(h.projectPath, "disk-etc", "secret"),
    join(h.projectPath, "host-out", "secret")
  ]) {
    const res = await h.inject({ method: "GET", url: `/api/fs/read?path=${q(path)}` });
    assert.equal(res.statusCode, 403, `${path}: ${res.body}`);
    assert.equal(res.json().code, "FS_FORBIDDEN");
  }
  const write = await h.inject({ method: "PUT", url: "/api/fs/write", payload: { path: join(h.projectPath, "box-etc", "x"), content: "x" } });
  assert.equal(write.statusCode, 403);
  const upload = await h.inject({
    method: "POST",
    url: `/api/fs/upload?destDir=${q(join(h.projectPath, "box-etc"))}&relativePath=x.bin`,
    headers: { "content-type": "application/octet-stream" },
    payload: Buffer.from("x")
  });
  assert.equal(upload.statusCode, 403);
  assert.ok(!existsSync(h.connection.local("/etc/x.bin")));

  // `..` resolves out of the project before routing: the host's own sandbox answers.
  const dotdot = await h.inject({ method: "GET", url: `/api/fs/read?path=${q(`${h.projectPath}/../../../../etc/passwd`)}` });
  assert.equal(dotdot.statusCode, 403);
});

test("a box listing's names that are no single segment (`..`, separators, NUL) are dropped, never joined into paths", async (t) => {
  const h = await harness(t);
  await h.put("ok.txt", "ok");
  const request = h.connection.request.bind(h.connection);
  h.connection.request = (async (method: string, params: unknown, options?: unknown) => {
    const result = await (request as (m: string, p: unknown, o?: unknown) => Promise<unknown>)(method, params, options);
    if (method !== "fs.readdir") return result;
    const fake = (name: string) => ({ name, kind: "file", size: 1, mtimeMs: 0 });
    return [...(result as unknown[]), fake("../../../../etc/passwd"), fake(".."), fake("."), fake(""), fake("a\\b"), fake("nul\0x"), fake("sub/dir")];
  }) as typeof h.connection.request;
  const res = await h.inject({ method: "GET", url: `/api/fs?path=${q(h.projectPath)}` });
  assert.equal(res.statusCode, 200, res.body);
  const body = res.json() as FsListResponse;
  assert.deepEqual(body.entries.map((entry) => entry.name), ["ok.txt"]);
  assert.ok(body.entries.every((entry) => entry.path.startsWith(`${h.projectPath}/`)));
});

test("uploads route on where the file lands, and a host link into a box project is refused (never the host stub)", async (t) => {
  const h = await harness(t);
  const upload = (destDir: string, relativePath: string) =>
    h.inject({
      method: "POST",
      url: `/api/fs/upload?destDir=${q(destDir)}&relativePath=${q(relativePath)}`,
      headers: { "content-type": "application/octet-stream" },
      payload: Buffer.from("x")
    });
  // A folder upload into the workspace whose first segment is the box project's folder.
  const intoWorkspace = await upload(join(h.workspacesDir, "acme"), "engine/a.txt");
  assert.equal(intoWorkspace.statusCode, 400, intoWorkspace.body);
  assert.equal(intoWorkspace.json().code, "INVALID_REQUEST");
  await hostStubIsEmpty(h);
  await assert.rejects(h.get("a.txt"));
  // Next to the box project, a host upload still goes to the host.
  const beside = await upload(join(h.workspacesDir, "acme"), "notes/b.txt");
  assert.equal(beside.statusCode, 200, beside.body);
  assert.equal(await readFile(join(h.workspacesDir, "acme", "notes", "b.txt"), "utf8"), "x");

  // A host symlink to the box project's folder: every route refuses it.
  const alias = join(h.workspacesDir, "acme", "alias");
  await symlink(h.projectPath, alias);
  // A link to a file the stub does not have.
  const dangling = join(h.workspacesDir, "acme", "dangling");
  await symlink(join(h.projectPath, "w.txt"), dangling);
  await h.put("kept.txt", "box");
  const viaAlias = [
    await h.inject({ method: "GET", url: `/api/fs?path=${q(alias)}` }),
    await h.inject({ method: "GET", url: `/api/fs/read?path=${q(join(alias, "kept.txt"))}` }),
    await h.inject({ method: "PUT", url: "/api/fs/write", payload: { path: join(alias, "x.txt"), content: "x" } }),
    await h.inject({ method: "POST", url: "/api/fs/create", payload: { path: join(alias, "d"), kind: "dir" } }),
    await upload(alias, "y.txt"),
    await upload(join(h.workspacesDir, "acme"), "alias/z.txt"),
    await h.inject({ method: "PUT", url: "/api/fs/write", payload: { path: dangling, content: "x" } })
  ];
  for (const res of viaAlias) {
    assert.equal(res.statusCode, 403, res.body);
    assert.equal(res.json().code, "FS_FORBIDDEN");
  }
  await hostStubIsEmpty(h);
});

test("a box that is not connected answers 409 BOX_NOT_READY; a destroyed one 410", async (t) => {
  const h = await harness(t);
  const path = await h.put("a.txt", "a");
  h.connection.setConnected(false);
  const requests = [
    { method: "GET" as const, url: `/api/fs?path=${q(h.projectPath)}` },
    { method: "GET" as const, url: `/api/fs/read?path=${q(path)}` },
    { method: "GET" as const, url: `/api/fs/search?path=${q(h.projectPath)}&q=a` },
    { method: "GET" as const, url: `/api/fs/download?path=${q(path)}` },
    { method: "PUT" as const, url: "/api/fs/write", payload: { path, content: "b" } },
    { method: "DELETE" as const, url: `/api/fs?path=${q(path)}` }
  ];
  for (const request of requests) {
    const res = await h.inject(request);
    assert.equal(res.statusCode, 409, `${request.method} ${request.url}: ${res.body}`);
    assert.equal(res.json().code, "BOX_NOT_READY");
  }
  const upload = await h.inject({
    method: "POST",
    url: `/api/fs/upload?destDir=${q(h.projectPath)}&relativePath=x.bin`,
    headers: { "content-type": "application/octet-stream" },
    payload: Buffer.from("x")
  });
  assert.equal(upload.statusCode, 409);
  assert.equal(upload.headers.connection, "close");

  h.connection.setConnected(true);
  h.registry.record.state = "destroyed";
  const gone = await h.inject({ method: "GET", url: `/api/fs/read?path=${q(path)}` });
  assert.equal(gone.statusCode, 410);
  assert.equal(gone.json().code, "BOX_DESTROYED");
  // A host path next to it is untouched by the box's state.
  const hostRes = await h.inject({ method: "GET", url: `/api/fs?path=${q(join(h.workspacesDir, "acme"))}` });
  assert.equal(hostRes.statusCode, 200);
});

// --- Windows mapping, end to end ---------------------------------------------------------

test("a Windows box that reports no inode: a rename onto another file whose name differs only in case is refused", async (t) => {
  const h = await harness(t, { windows: true });
  await h.put("Src/Main.cs", "one");
  await h.put("Src/main.cs", "two");
  if ((await readdir(h.local("Src"))).length < 2) return t.skip("the disk folds case");
  const os = h.connection.sys.os;
  h.connection.sys.os = "win32";
  try {
    const res = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: join(h.projectPath, "Src", "Main.cs"), newName: "main.cs" } });
    assert.equal(res.statusCode, 409, res.body);
    assert.equal(res.json().code, "FS_EXISTS");
  } finally {
    h.connection.sys.os = os;
  }
  assert.equal((await h.get("Src/main.cs")).toString(), "two");
});

test("a Windows box: every path in and out is a host path", async (t) => {
  const h = await harness(t, { windows: true });
  await h.put("Src/Main.cs", "class Main { /* needle */ }\n");
  const list = (await h.inject({ method: "GET", url: `/api/fs?path=${q(join(h.projectPath, "Src"))}` })).json() as FsListResponse;
  assert.deepEqual(list.entries.map((entry) => entry.path), [join(h.projectPath, "Src", "Main.cs")]);
  assert.equal(list.path, join(h.projectPath, "Src"));
  assert.ok(
    h.connection.calls.some((call) => (call.params as { path?: string }).path?.startsWith("C:\\orq\\")),
    "the box was asked for C:\\orq\\… paths"
  );

  const read = (await h.inject({ method: "GET", url: `/api/fs/read?path=${q(join(h.projectPath, "Src", "Main.cs"))}` })).json() as FsReadResponse;
  assert.equal(read.path, join(h.projectPath, "Src", "Main.cs"));

  // Case-only rename: the box reports no inode, the names match but for case.
  const request = h.connection.request.bind(h.connection);
  const sourcePath = hostToBoxPath(h.connection.paths, join(h.projectPath, "Src", "Main.cs"));
  const targetPath = hostToBoxPath(h.connection.paths, join(h.projectPath, "Src", "main.cs"));
  h.connection.request = (async (method: string, params: { path?: string }, options?: unknown) => {
    const path = method === "fs.stat" && params.path === targetPath ? sourcePath : params.path;
    return (request as (m: string, p: unknown, o?: unknown) => Promise<unknown>)(method, { ...params, ...(path ? { path } : {}) }, options);
  }) as typeof h.connection.request;
  const os = h.connection.sys.os;
  h.connection.sys.os = "win32";
  try {
    const renamed = await h.inject({ method: "POST", url: "/api/fs/rename", payload: { path: join(h.projectPath, "Src", "Main.cs"), newName: "main.cs" } });
    assert.equal(renamed.statusCode, 200, renamed.body);
  } finally {
    h.connection.sys.os = os;
    h.connection.request = request;
  }

  const uploaded = await h.inject({
    method: "POST",
    url: `/api/fs/upload?destDir=${q(join(h.projectPath, "Src"))}&relativePath=${q("deep/file.txt")}`,
    headers: { "content-type": "application/octet-stream" },
    payload: Buffer.from("hello")
  });
  assert.equal((uploaded.json() as FsUploadResponse).path, join(h.projectPath, "Src", "deep", "file.txt"));

  if (rgAvailable) {
    const found = (await h.inject({ method: "GET", url: `/api/fs/search?path=${q(h.projectPath)}&q=needle` })).json() as FsSearchResponse;
    assert.deepEqual(found.files.map((file) => file.path), ["Src/main.cs"]);
    assert.ok(h.connection.execs.some((exec) => exec.command === "rg" && exec.args[0] === "--path-separator"));
  }

  h.connection.request = (async (method: string, params: { path?: string }, options?: unknown) => {
    // Real agent errors name Windows box paths, rather than this fixture's Linux disk path.
    if (method === "fs.stat" && params.path?.endsWith("nope.txt")) {
      throw Object.assign(new Error(`rename ${params.path} ${params.path}.bak: Access is denied.`), { code: "EACCES" });
    }
    return (request as (m: string, p: unknown, o?: unknown) => Promise<unknown>)(method, params, options);
  }) as typeof h.connection.request;
  const denied = join(h.projectPath, "Bob's Docs, old", "nope.txt");
  const missing = await h.inject({ method: "GET", url: `/api/fs/read?path=${q(denied)}` });
  assert.equal(missing.statusCode, 400);
  assert.equal(missing.json().message, `rename ${denied} ${denied}.bak: Access is denied.`, "error messages name host paths");
  await hostStubIsEmpty(h);
});
