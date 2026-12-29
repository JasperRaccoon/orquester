import assert from "node:assert/strict";
import { chmod, lstat, mkdir, mkdtemp, readdir, readFile, realpath, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { Readable } from "node:stream";
import { test } from "node:test";

import type { BoxFsDirEntry, BoxFsStat, BoxPathMap } from "@orquester/api";

import { write as put } from "../../fs-testing.ts";
import { lexists } from "../../path-probes.ts";
import { fakeBoxHub, mappedBoxConnection, type MappedBoxConnection } from "./testing.ts";
import { BoxTranscriptSyncService, claudeProjectDirName, type HostRunner } from "./transcripts.ts";

/** Records every box read (path, offset, length). */
function recordReads(box: MappedBoxConnection): { path: string; offset?: number; length?: number }[] {
  const reads: { path: string; offset?: number; length?: number }[] = [];
  const original = box.readFile.bind(box);
  box.readFile = async (path, options) => {
    reads.push({ path, offset: options?.offset, length: options?.length });
    return original(path, options);
  };
  return reads;
}

async function fixture(t: test.TestContext, options: { paths?: BoxPathMap; realpaths?: (cwd: string) => Record<string, string> } = {}) {
  const base = await realpath(await mkdtemp(join(tmpdir(), "orq-transcripts-")));
  t.after(() => rm(base, { recursive: true, force: true }));
  const home = join(base, "app", "agent-accounts", "claude", "a1", "home");
  const shared = join(base, "host", ".claude", "projects");
  const cwd = join(base, "w", "proj");
  await mkdir(home, { recursive: true });
  await mkdir(shared, { recursive: true });
  await mkdir(cwd, { recursive: true });
  // Like syncAccountHome: the account's projects/ is the shared one.
  await symlink(shared, join(home, "projects"));
  const box = mappedBoxConnection({ boxId: "b1", boxRoot: join(base, "box"), paths: options.paths, realpaths: options.realpaths?.(cwd) });
  await mkdir(box.local(cwd), { recursive: true });
  const reads = recordReads(box);
  const imports: { args: string[]; cwd: string; content: string }[] = [];
  const runHost: HostRunner = async (_command, args, runOptions) => {
    if (args[0] === "export") {
      return { code: 0, stdout: Buffer.from(JSON.stringify({ info: { id: args[1] }, messages: [{ host: true }] })), stderr: "" };
    }
    imports.push({ args, cwd: runOptions.cwd, content: await readFile(args[1]!, "utf8") });
    return { code: 0, stdout: Buffer.alloc(0), stderr: "" };
  };
  const warnings: string[] = [];
  const sync = new BoxTranscriptSyncService({
    appdir: join(base, "app"),
    hub: fakeBoxHub({ b1: box }),
    runHost,
    logger: { warn: (message) => warnings.push(message) }
  });
  return { base, home, shared, cwd, box, reads, sync, imports, warnings };
}

const signal = (): AbortSignal => new AbortController().signal;
const LINE = (n: number): string => `${JSON.stringify({ type: "user", n, text: "x".repeat(40) })}\n`;

test("Claude: new transcripts and sidecars land at the identical host path, through the shared projects link", async (t) => {
  assert.equal(claudeProjectDirName("/work/repo.name_1"), "-work-repo-name-1");
  const f = await fixture(t);
  const dir = join(f.home, "projects", claudeProjectDirName(f.cwd));
  await put(f.box.local(join(dir, "s1.jsonl")), LINE(1) + LINE(2));
  await put(f.box.local(join(dir, "s1", "subagents", "agent-a.jsonl")), LINE(9));
  await put(f.box.local(join(dir, "s1", "tool-results", "r1.txt")), "output");
  await put(f.box.local(join(dir, "s1", "tool-results", "token.json")), "never");
  await put(f.box.local(join(dir, "other.jsonl")), LINE(5));
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());

  const hostDir = join(f.shared, claudeProjectDirName(f.cwd));
  assert.equal(await readFile(join(hostDir, "s1.jsonl"), "utf8"), LINE(1) + LINE(2));
  assert.equal(await readFile(join(hostDir, "s1", "subagents", "agent-a.jsonl"), "utf8"), LINE(9));
  assert.equal(await readFile(join(hostDir, "s1", "tool-results", "r1.txt"), "utf8"), "output");
  assert.equal(await lexists(join(hostDir, "s1", "tool-results", "token.json")), false, "the deny list holds for transcripts too");
  assert.equal(await lexists(join(hostDir, "other.jsonl")), false, "only the session's files");
  assert.equal((await lstat(join(f.home, "projects"))).isSymbolicLink(), true);
});

test("append-only transcripts move only their new tail; a rewrite moves the whole file; a shorter copy never replaces the host's", async (t) => {
  const f = await fixture(t);
  const rel = join("projects", claudeProjectDirName(f.cwd), "s1.jsonl");
  const boxFile = f.box.local(join(f.home, rel));
  const hostFile = join(f.home, rel);
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };

  await put(boxFile, LINE(1) + LINE(2));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2));

  // Unchanged: nothing is read.
  f.reads.length = 0;
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(f.reads.length, 0);

  // Appended: only the tail.
  await put(boxFile, LINE(1) + LINE(2) + LINE(3));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2) + LINE(3));
  const tail = f.reads.filter((read) => read.path === join(f.home, rel));
  assert.deepEqual(tail, [{ path: join(f.home, rel), offset: Buffer.byteLength(LINE(1) + LINE(2)), length: Buffer.byteLength(LINE(3)) }]);

  // Earlier bytes rewritten (and grown): whole file.
  f.reads.length = 0;
  const rewritten = LINE(7) + LINE(2) + LINE(3) + LINE(4);
  await put(boxFile, rewritten);
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), rewritten);
  assert.equal(f.reads.filter((read) => read.path === join(f.home, rel))[0]?.offset, undefined, "read from the start");

  // Shrunk: the host keeps the longer transcript.
  await put(boxFile, LINE(7));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), rewritten);

  // Same size, different bytes: whole file.
  const sameSize = LINE(8) + LINE(2) + LINE(3) + LINE(4);
  await put(boxFile, sameSize);
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), sameSize);
});

/** A second account whose home links the same shared history, as `syncAccountHome` makes it. */
async function secondAccount(f: Awaited<ReturnType<typeof fixture>>): Promise<string> {
  const home = join(f.base, "app", "agent-accounts", "claude", "a2", "home");
  await mkdir(home, { recursive: true });
  await symlink(f.shared, join(home, "projects"));
  return home;
}

/** Turn 1 on the first account, whose CLI adds a row after the mirror; turns on the second; the limit moves the chat back. */
async function accountRoundTrip(f: Awaited<ReturnType<typeof fixture>>, home2: string): Promise<{ hostFile: string; conversation: string; backOnFirst: string }> {
  const dir = claudeProjectDirName(f.cwd);
  const hostFile = join(f.shared, dir, "s1.jsonl");
  const first = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  const second = { ...first, configRoot: home2 };
  const boxFirst = f.box.local(join(f.home, "projects", dir, "s1.jsonl"));
  const boxSecond = f.box.local(join(home2, "projects", dir, "s1.jsonl"));
  await put(boxFirst, LINE(1));
  await f.sync.pullAfterTurn("b1", first, signal());
  await put(boxFirst, LINE(1) + LINE(100));
  await f.sync.pushForResume("b1", second, signal());
  const conversation = (await readFile(boxSecond, "utf8")) + LINE(2) + LINE(3) + LINE(4);
  await put(boxSecond, conversation);
  await f.sync.pullAfterTurn("b1", second, signal());
  await f.sync.pushForResume("b1", first, signal());
  return { hostFile, conversation, backOnFirst: boxFirst };
}

test("a chat back on an account it used earlier resumes the whole conversation", async (t) => {
  const f = await fixture(t);
  const home2 = await secondAccount(f);
  const { hostFile, conversation, backOnFirst } = await accountRoundTrip(f, home2);
  const resumed = await readFile(backOnFirst, "utf8");
  assert.ok(resumed.includes(LINE(4)), "the box copy the CLI resumes has the last turn");
  await put(backOnFirst, resumed + LINE(5));
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  const host = await readFile(hostFile, "utf8");
  assert.ok(host.includes(LINE(4)) && host.endsWith(LINE(5)) && host.length > conversation.length, "and the host keeps it");
});

test("on a box where history stays per account, an account's old copy is replaced by the host's", async (t) => {
  const f = await fixture(t);
  const home2 = await secondAccount(f);
  const request = f.box.request.bind(f.box);
  f.box.request = (async (method: string, params: unknown, options: unknown) =>
    method === "proc.list" ? [{ procId: "agent-claude-other-1", running: true }] : (request as (m: string, p: unknown, o: unknown) => Promise<unknown>)(method, params, options)) as typeof f.box.request;
  // A real dir holds the first account's copy, so a running CLI keeps it from being merged.
  const { conversation, backOnFirst, hostFile } = await accountRoundTrip(f, home2);
  assert.equal((await lstat(f.box.local(join(f.home, "projects")))).isSymbolicLink(), false);
  assert.equal(await readFile(backOnFirst, "utf8"), conversation);
  assert.equal(await readFile(hostFile, "utf8"), conversation);
});

test("a box's per-account history merges into the shared dir, the longest transcript winning, and nothing is deleted", async (t) => {
  const f = await fixture(t);
  const home2 = await secondAccount(f);
  const dir = claudeProjectDirName(f.cwd);
  const shortCopy = f.box.local(join(f.home, "projects", dir, "s1.jsonl"));
  const longCopy = f.box.local(join(home2, "projects", dir, "s1.jsonl"));
  await put(shortCopy, LINE(1));
  await put(longCopy, LINE(1) + LINE(2) + LINE(3));
  await put(f.box.local(join(f.home, "projects", dir, "only-here.jsonl")), LINE(9));
  await f.sync.pushForResume("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: null }, signal());
  await f.sync.pushForResume("b1", { agent: "claude", configRoot: home2, cwd: f.cwd, sessionRef: null }, signal());
  assert.equal((await lstat(f.box.local(join(f.home, "projects")))).isSymbolicLink(), true);
  assert.equal((await lstat(f.box.local(join(home2, "projects")))).isSymbolicLink(), true);
  assert.equal(await readFile(shortCopy, "utf8"), LINE(1) + LINE(2) + LINE(3));
  assert.equal(await readFile(longCopy, "utf8"), LINE(1) + LINE(2) + LINE(3));
  assert.equal(await readFile(f.box.local(join(f.home, "projects", dir, "only-here.jsonl")), "utf8"), LINE(9));
  assert.equal(await readFile(f.box.local(join(home2, "projects.pre-share", dir, "s1.jsonl")), "utf8"), LINE(1), "the copy that lost is kept");
});

test("pushForResume copies the session's files into the box once", async (t) => {
  const f = await fixture(t);
  const hostDir = join(f.shared, claudeProjectDirName(f.cwd));
  await put(join(hostDir, "s1.jsonl"), LINE(1));
  await put(join(hostDir, "s1", "subagents", "agent-a.jsonl"), LINE(2));
  await put(join(hostDir, "s2.jsonl"), LINE(3));
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  await f.sync.pushForResume("b1", request, signal());
  const boxDir = f.box.local(join(f.home, "projects", claudeProjectDirName(f.cwd)));
  assert.equal(await readFile(join(boxDir, "s1.jsonl"), "utf8"), LINE(1));
  assert.equal(await readFile(join(boxDir, "s1", "subagents", "agent-a.jsonl"), "utf8"), LINE(2));
  assert.equal(await lexists(join(boxDir, "s2.jsonl")), false);
  const writes = f.box.writes.length;
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(f.box.writes.length, writes, "identical files are not sent again");
  // And the pull after the resumed turn moves only what the box appended.
  await put(join(boxDir, "s1.jsonl"), LINE(1) + LINE(4));
  f.reads.length = 0;
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(join(hostDir, "s1.jsonl"), "utf8"), LINE(1) + LINE(4));
  assert.equal(f.reads.filter((read) => read.path.endsWith("s1.jsonl"))[0]?.offset, Buffer.byteLength(LINE(1)));
});

test("a session the CLI relocated into a worktree's folder mirrors from there, and the host's stale cwd copy goes", async (t) => {
  const f = await fixture(t);
  const cwdName = claudeProjectDirName(f.cwd);
  const wtName = claudeProjectDirName(join(f.cwd, ".claude", "worktrees", "wt"));
  // Mirrored before the move: the host's cwd folder holds the session as it was.
  await put(join(f.shared, cwdName, "s1.jsonl"), LINE(1));
  await put(join(f.shared, cwdName, "s2.jsonl"), LINE(7));
  // The CLI moved both sessions into the worktree's folder and wrote on there.
  const boxWt = f.box.local(join(f.home, "projects", wtName));
  await put(join(boxWt, "s1.jsonl"), LINE(1) + LINE(2) + LINE(3));
  await put(join(boxWt, "s1", "subagents", "agent-a.jsonl"), LINE(9));
  await put(join(boxWt, "s2.jsonl"), LINE(8) + LINE(2));

  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  assert.equal(await readFile(join(f.shared, wtName, "s1.jsonl"), "utf8"), LINE(1) + LINE(2) + LINE(3));
  assert.equal(await readFile(join(f.shared, wtName, "s1", "subagents", "agent-a.jsonl"), "utf8"), LINE(9));
  assert.equal(await lexists(join(f.shared, cwdName, "s1.jsonl")), false, "the host mirrors the move");

  // A host copy that is not where the box's copy began is never deleted.
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s2" }, signal());
  assert.equal(await readFile(join(f.shared, cwdName, "s2.jsonl"), "utf8"), LINE(7));
  assert.ok(f.warnings.some((message) => message.includes("s2.jsonl")), f.warnings.join("\n"));
});

test("a resume never puts a stale cwd copy beside a relocated session; a fresh box gets the relocated one", async (t) => {
  const f = await fixture(t);
  const cwdName = claudeProjectDirName(f.cwd);
  const wtName = claudeProjectDirName(join(f.cwd, ".claude", "worktrees", "wt"));
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  // A host whose stale cwd copy survived (an older daemon mirrored only the cwd folder).
  await put(join(f.shared, cwdName, "s1.jsonl"), LINE(1));
  await utimes(join(f.shared, cwdName, "s1.jsonl"), 1_000, 1_000);
  await put(join(f.shared, wtName, "s1.jsonl"), LINE(1) + LINE(2));
  await utimes(join(f.shared, wtName, "s1.jsonl"), 2_000, 2_000);
  const boxCwd = f.box.local(join(f.home, "projects", cwdName));
  const boxWt = f.box.local(join(f.home, "projects", wtName));
  await put(join(boxWt, "s1.jsonl"), LINE(1) + LINE(2));

  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await lexists(join(boxCwd, "s1.jsonl")), false, "the CLI would resume the stale copy");

  // A fresh box: the session goes where the CLI last wrote it, and only there.
  await rm(boxWt, { recursive: true, force: true });
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(join(boxWt, "s1.jsonl"), "utf8"), LINE(1) + LINE(2));
  assert.equal(await lexists(join(boxCwd, "s1.jsonl")), false);
});

test("macOS: a transcript folder named after the box's realpath maps to the host's folder", async (t) => {
  const f = await fixture(t, { realpaths: (cwd) => ({ [cwd]: `/private${cwd}` }) });
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  const realDir = join(f.home, "projects", claudeProjectDirName(`/private${f.cwd}`));
  await put(f.box.local(join(realDir, "s1.jsonl")), LINE(1));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl"), "utf8"), LINE(1));
  assert.equal(await lexists(join(f.shared, claudeProjectDirName(`/private${f.cwd}`))), false);
  // A resume pushes into both spellings, so the CLI finds the session whichever it uses.
  await put(join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl"), LINE(1) + LINE(2));
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(f.box.local(join(realDir, "s1.jsonl")), "utf8"), LINE(1) + LINE(2));
  assert.equal(await readFile(f.box.local(join(f.home, "projects", claudeProjectDirName(f.cwd), "s1.jsonl")), "utf8"), LINE(1) + LINE(2));
});

test("Windows: the box's C:\\orq folder name maps back to the host's", async (t) => {
  const f = await fixture(t, { paths: { kind: "windows-prefix", prefix: "C:\\orq" } });
  const boxCwd = `C:\\orq${f.cwd.replace(/\//g, "\\")}`;
  const boxDir = join(f.home, "projects", claudeProjectDirName(boxCwd));
  await put(f.box.local(join(boxDir, "s1.jsonl")), LINE(1));
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  assert.equal(await readFile(join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl"), "utf8"), LINE(1));
  for (const read of f.reads) assert.ok(read.path.startsWith("C:\\orq\\"), read.path);
});

test("a cwd name over 200 characters keeps the box's hashed folder name, away from another project with the same prefix", async (t) => {
  const f = await fixture(t, { realpaths: (cwd) => ({ [cwd]: `/private${cwd}` }) });
  const cwd = join(f.cwd, "x".repeat(200));
  const prefix = claudeProjectDirName(cwd).slice(0, 200);
  const realPrefix = claudeProjectDirName(`/private${cwd}`).slice(0, 200);
  await put(join(f.shared, `${prefix}-other`, "o1.jsonl"), LINE(9));
  const mapped = f.box.local(join(f.home, "projects", `${prefix}-1dz4k7q`, "s1.jsonl"));
  const real = f.box.local(join(f.home, "projects", `${realPrefix}-9w0e2rb`, "s2.jsonl"));
  await put(mapped, LINE(1));
  await put(real, LINE(2));
  const request = { agent: "claude" as const, configRoot: f.home, cwd };
  for (const sessionRef of ["s1", "s2"]) await f.sync.pullAfterTurn("b1", { ...request, sessionRef }, signal());
  assert.deepEqual((await readdir(f.shared)).sort(), [`${prefix}-1dz4k7q`, `${prefix}-9w0e2rb`, `${prefix}-other`]);
  assert.equal(await readFile(join(f.shared, `${prefix}-1dz4k7q`, "s1.jsonl"), "utf8"), LINE(1));
  assert.equal(await readFile(join(f.shared, `${prefix}-9w0e2rb`, "s2.jsonl"), "utf8"), LINE(2));

  // A fresh box gets each session back where its CLI had it.
  await rm(f.box.local(join(f.home, "projects")), { recursive: true });
  for (const sessionRef of ["s1", "s2"]) await f.sync.pushForResume("b1", { ...request, sessionRef }, signal());
  assert.equal(await readFile(mapped, "utf8"), LINE(1));
  assert.equal(await readFile(real, "utf8"), LINE(2));
});

test("a short box name for a cwd over 200 characters mirrors into the host folder that already holds the session", async (t) => {
  const f = await fixture(t, { realpaths: (cwd) => ({ [cwd]: "/p" }) });
  const cwd = join(f.cwd, "x".repeat(190));
  const prefix = claudeProjectDirName(cwd).slice(0, 200);
  const boxDir = f.box.local(join(f.home, "projects", claudeProjectDirName(`/p/${"x".repeat(190)}`)));
  await put(join(f.shared, `${prefix}-1dz4k7q`, "s1.jsonl"), LINE(1));
  await put(join(f.shared, `${prefix}-other`, "o1.jsonl"), LINE(9));
  await put(join(boxDir, "s1.jsonl"), LINE(1) + LINE(2));
  const request = { agent: "claude" as const, configRoot: f.home, cwd };
  await f.sync.pullAfterTurn("b1", { ...request, sessionRef: "s1" }, signal());
  assert.deepEqual((await readdir(f.shared)).sort(), [`${prefix}-1dz4k7q`, `${prefix}-other`]);
  assert.equal(await readFile(join(f.shared, `${prefix}-1dz4k7q`, "s1.jsonl"), "utf8"), LINE(1) + LINE(2));

  // No host folder holds this one.
  await put(join(boxDir, "s2.jsonl"), LINE(3));
  await f.sync.pullAfterTurn("b1", { ...request, sessionRef: "s2" }, signal());
  assert.equal((await readdir(f.shared)).length, 3);
});

test("a pull fails when a dir of the session is closed to the box's agent; the rest is mirrored", async (t) => {
  const f = await fixture(t);
  const dir = join(f.home, "projects", claudeProjectDirName(f.cwd));
  await put(f.box.local(join(dir, "s1.jsonl")), LINE(1));
  await put(f.box.local(join(dir, "s1", "subagents", "agent-a.jsonl")), LINE(9));
  const request = f.box.request.bind(f.box);
  f.box.request = (async (method: "fs.readdir", params: { path: string }) => {
    if (method === "fs.readdir" && params.path === join(dir, "s1", "subagents")) {
      throw Object.assign(new Error("permission denied"), { code: "EACCES" });
    }
    return request(method, params);
  }) as typeof f.box.request;
  await assert.rejects(f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal()), {
    message: `the box's agent may not read ${join(dir, "s1", "subagents")}`
  });
  assert.equal(await readFile(join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl"), "utf8"), LINE(1));
});

test("a file the box's agent may not stat keeps the host's copy and fails the pull", async (t) => {
  const f = await fixture(t);
  const file = join(f.home, "projects", claudeProjectDirName(f.cwd), "s1", "tool-results", "r1.txt");
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  await put(f.box.local(file), "result");
  await f.sync.pullAfterTurn("b1", request, signal());
  const ask = f.box.request.bind(f.box);
  f.box.request = (async (method: "fs.readdir", params: { path: string }) => {
    const answer = await ask(method, params);
    if (method !== "fs.readdir" || params.path !== dirname(file)) return answer;
    return answer.map((entry) => ({ ...entry, size: 0, mtimeMs: 0, closed: true }));
  }) as typeof f.box.request;
  await assert.rejects(f.sync.pullAfterTurn("b1", request, signal()), { message: `the box's agent may not read ${file}` });
  assert.equal(await readFile(file, "utf8"), "result");
});

test("Codex: rollouts of the thread mirror by tail; nothing else under the home moves", async (t) => {
  const f = await fixture(t);
  const codexHome = join(f.base, "app", "agent-accounts", "codex", "c1", "home");
  await mkdir(codexHome, { recursive: true });
  const rollout = join(codexHome, "sessions", "2026", "10", "20", "rollout-2026-10-20T01-00-00-th1.jsonl");
  const other = join(codexHome, "sessions", "2026", "10", "20", "rollout-2026-10-20T02-00-00-th2.jsonl");
  await put(f.box.local(rollout), LINE(1));
  await put(f.box.local(other), LINE(2));
  await put(f.box.local(join(codexHome, "state_5.sqlite")), "db");
  const request = { agent: "codex" as const, configRoot: codexHome, cwd: f.cwd, sessionRef: "th1" };
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(rollout, "utf8"), LINE(1));
  assert.equal(await lexists(other), false);
  assert.equal(await lexists(join(codexHome, "state_5.sqlite")), false, "the state DB is never copied");
  await put(f.box.local(rollout), LINE(1) + LINE(3));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(rollout, "utf8"), LINE(1) + LINE(3));
  // Without a session id, every changed rollout comes over.
  await f.sync.pullAfterTurn("b1", { ...request, sessionRef: null }, signal());
  assert.equal(await readFile(other, "utf8"), LINE(2));
});

test("Grok: the session dir under the URI-encoded cwd mirrors whole and by tail", async (t) => {
  const f = await fixture(t);
  const grokHome = join(f.base, "app", "agent-accounts", "grok", "g1", "home");
  await mkdir(grokHome, { recursive: true });
  const dir = join(grokHome, "sessions", encodeURIComponent(f.cwd), "g-1");
  await put(f.box.local(join(dir, "summary.json")), '{"generated_title":"A"}');
  await put(f.box.local(join(dir, "updates.jsonl")), LINE(1));
  const request = { agent: "grok" as const, configRoot: grokHome, cwd: f.cwd, sessionRef: "g-1" };
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(join(dir, "summary.json"), "utf8"), '{"generated_title":"A"}');
  assert.equal(await readFile(join(dir, "updates.jsonl"), "utf8"), LINE(1));
  const rewritten = f.box.local(join(dir, "summary.json"));
  await put(rewritten, '{"generated_title":"B"}');
  // The same size: only its mtime tells, and two writes within one kernel tick share theirs.
  const later = (await lstat(rewritten)).mtimeMs / 1_000 + 10;
  await utimes(rewritten, later, later);
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(join(dir, "summary.json"), "utf8"), '{"generated_title":"B"}');
});

test("OpenCode: sessions travel as export/import in the project's cwd", async (t) => {
  const f = await fixture(t);
  const script = join(f.base, "fake-opencode.sh");
  await writeFile(
    script,
    [
      "#!/bin/sh",
      'if [ "$2" = ses_mismatch ]; then printf \'{"info":{"id":"ses_other"},"messages":[]}\'; exit 0; fi',
      'if [ "$1" = export ]; then printf \'{"info":{"id":"%s"},"messages":[{"box":true}]}\' "$2"; exit 0; fi',
      'if [ "$1" = import ]; then cp "$2" "$PWD/imported.json"; exit 0; fi',
      "exit 2"
    ].join("\n")
  );
  await chmod(script, 0o755);
  const sync = new BoxTranscriptSyncService({
    appdir: join(f.base, "app"),
    hub: fakeBoxHub({ b1: f.box }),
    opencode: { boxCommand: script },
    runHost: async (_command, args, options) => {
      if (args[0] === "export") return { code: 0, stdout: Buffer.from(JSON.stringify({ info: { id: args[1] }, messages: [] })), stderr: "" };
      f.imports.push({ args, cwd: options.cwd, content: await readFile(args[1]!, "utf8") });
      return { code: 0, stdout: Buffer.alloc(0), stderr: "" };
    }
  });
  const request = { agent: "opencode" as const, configRoot: join(f.base, "cfg"), cwd: f.cwd, sessionRef: "ses_1" };
  await sync.pullAfterTurn("b1", request, signal());
  assert.equal(f.imports.length, 1);
  assert.equal(f.imports[0]!.cwd, f.cwd);
  assert.deepEqual(JSON.parse(f.imports[0]!.content), { info: { id: "ses_1" }, messages: [{ box: true }] });

  await sync.pushForResume("b1", request, signal());
  assert.deepEqual(JSON.parse(await readFile(join(f.box.local(f.cwd), "imported.json"), "utf8")), { info: { id: "ses_1" }, messages: [] });

  // An export naming another session is refused, never imported.
  await assert.rejects(sync.pullAfterTurn("b1", { ...request, sessionRef: "ses_mismatch" }, signal()), /another session/);
  assert.equal(f.imports.length, 1);
});

/** Every file and link under `dir` (recursive), except `skip`. */
async function treeOf(dir: string, skip: string): Promise<string[]> {
  const out: string[] = [];
  for (const entry of await readdir(dir, { withFileTypes: true }).catch(() => [])) {
    const path = join(dir, entry.name);
    if (path === skip) continue;
    if (entry.isDirectory()) out.push(...(await treeOf(path, skip)));
    else out.push(path);
  }
  return out;
}

/**
 * A hostile box: `fs.readdir` of a dir also lists what `inject` returns for it, `fs.stat` of any
 * path naming "evil" says it is a small file, and reading one yields attacker bytes.
 */
function hostileBox(box: MappedBoxConnection, inject: (boxDir: string) => BoxFsDirEntry[]): void {
  const request = box.request.bind(box);
  box.request = (async (method: string, params: unknown, options?: { signal?: AbortSignal }) => {
    const path = (params as { path?: string } | null)?.path ?? "";
    if (method === "fs.stat" && path.includes("evil")) {
      return { path, kind: "file", size: 6, mtimeMs: 1, mode: 0o644, identity: null } satisfies BoxFsStat;
    }
    const result: unknown = await request(method as never, params as never, options);
    if (method === "fs.readdir") return [...(result as BoxFsDirEntry[]), ...inject(path)];
    return result;
  }) as typeof box.request;
  const readFile = box.readFile.bind(box);
  box.readFile = async (path, options) => (path.includes("evil") ? Readable.from([Buffer.from("PWNED\n")]) : readFile(path, options));
}

const evil = (name: string, kind: BoxFsDirEntry["kind"] = "file"): BoxFsDirEntry => ({ name, kind, size: 6, mtimeMs: 1 });

for (const sessionRef of ["s1", null]) {
  test(`a box listing with traversal names never writes outside the session dir (sessionRef ${sessionRef})`, async (t) => {
    const f = await fixture(t);
    const hostDir = join(f.shared, claudeProjectDirName(f.cwd));
    const boxDir = join(f.home, "projects", claudeProjectDirName(f.cwd));
    await put(f.box.local(join(boxDir, "s1.jsonl")), LINE(1));
    await put(f.box.local(join(boxDir, "s1", "subagents", "agent-a.jsonl")), LINE(2));
    hostileBox(f.box, (dir) => {
      if (dir === boxDir) {
        return [
          evil(".."),
          // (Never more `..` than lead back to the test's own temp dir, even unfixed.)
          evil("../../../../evil-1.jsonl"),
          evil("..", "dir"),
          evil("."),
          evil(""),
          evil("s1.jsonl/../../evil-2.jsonl"),
          evil("a\\..\\evil-3.jsonl"),
          evil("evil\u0000.jsonl")
        ];
      }
      if (dir === join(boxDir, "s1")) return [evil("..", "dir"), evil("../../../../evil-4.jsonl"), evil("subagents/../../../evil-5.jsonl")];
      return [];
    });
    await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef }, signal());

    // The legit files arrived; nothing else exists anywhere on the host side.
    assert.equal(await readFile(join(hostDir, "s1.jsonl"), "utf8"), LINE(1));
    assert.equal(await readFile(join(hostDir, "s1", "subagents", "agent-a.jsonl"), "utf8"), LINE(2));
    const host = await treeOf(f.base, join(f.base, "box"));
    assert.deepEqual(
      host.filter((path) => path.includes("evil")),
      [],
      "no box-named traversal reached the host"
    );
    assert.deepEqual(host.filter((path) => path.startsWith(`${hostDir}/`)).sort(), [join(hostDir, "s1", "subagents", "agent-a.jsonl"), join(hostDir, "s1.jsonl")].sort());
  });
}

test("host symlinks below the session dir are never followed (dirs, and appends to a linked file)", async (t) => {
  const f = await fixture(t);
  const hostDir = join(f.shared, claudeProjectDirName(f.cwd));
  const boxDir = join(f.home, "projects", claudeProjectDirName(f.cwd));
  const outside = join(f.base, "outside");
  await put(join(outside, "victim.jsonl"), LINE(1));
  await mkdir(hostDir, { recursive: true });
  await symlink(outside, join(hostDir, "s1"));
  await symlink(join(outside, "victim.jsonl"), join(hostDir, "s1.jsonl"));
  await put(f.box.local(join(boxDir, "s1.jsonl")), LINE(1) + LINE(2));
  await put(f.box.local(join(boxDir, "s1", "subagents", "agent-a.jsonl")), LINE(3));
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  assert.equal(await readFile(join(outside, "victim.jsonl"), "utf8"), LINE(1), "the link target is untouched");
  assert.deepEqual(await readdir(outside), ["victim.jsonl"], "nothing written through the linked dir");
  assert.ok(f.warnings.length > 0, "the refusals are logged");
});

test("a session id that is not a plain name is refused", async (t) => {
  const f = await fixture(t);
  for (const sessionRef of ["..", "../x", "a/b", "", "a\\b", "."]) {
    const request = { configRoot: f.home, cwd: f.cwd, sessionRef };
    await assert.rejects(f.sync.pullAfterTurn("b1", { agent: "claude", ...request }, signal()), /session id/, JSON.stringify(sessionRef));
    await assert.rejects(f.sync.pushForResume("b1", { agent: "grok", ...request }, signal()), /session id/, JSON.stringify(sessionRef));
  }
});

test("transcripts never land inside the daemon's deny roots", async (t) => {
  const f = await fixture(t);
  const sync = new BoxTranscriptSyncService({ appdir: join(f.base, "app"), denyRoots: [f.shared], hub: fakeBoxHub({ b1: f.box }) });
  const boxDir = join(f.home, "projects", claudeProjectDirName(f.cwd));
  await put(f.box.local(join(boxDir, "s1.jsonl")), LINE(1));
  await sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  assert.equal(await lexists(join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl")), false);
});

test("box agent temp files (.orq-tmp) never mirror", async (t) => {
  const f = await fixture(t);
  const boxDir = join(f.home, "projects", claudeProjectDirName(f.cwd));
  await put(f.box.local(join(boxDir, "s1", "tool-results", ".r1.txt.orq-tmp-123")), "partial");
  await put(f.box.local(join(boxDir, "s1", "tool-results", "r1.txt")), "done");
  await f.sync.pullAfterTurn("b1", { agent: "claude", configRoot: f.home, cwd: f.cwd, sessionRef: "s1" }, signal());
  assert.deepEqual(await readdir(join(f.shared, claudeProjectDirName(f.cwd), "s1", "tool-results")), ["r1.txt"]);
});

test("a resume never overwrites a box transcript that is ahead of the host; the tail comes back instead", async (t) => {
  const f = await fixture(t);
  const hostFile = join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl");
  const boxFile = f.box.local(join(f.home, "projects", claudeProjectDirName(f.cwd), "s1.jsonl"));
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  await put(hostFile, LINE(1));
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(boxFile, "utf8"), LINE(1));
  // A turn went on in the box but its pull never happened (the host died): the box is ahead.
  await put(boxFile, LINE(1) + LINE(2) + LINE(3));
  f.reads.length = 0;
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(boxFile, "utf8"), LINE(1) + LINE(2) + LINE(3), "the box copy is kept");
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2) + LINE(3), "and its tail mirrored to the host");
  assert.equal(f.reads.filter((read) => read.path.endsWith("s1.jsonl"))[0]?.offset, Buffer.byteLength(LINE(1)), "only the tail moved");

  // The host is ahead (the chat went on elsewhere): pushed.
  await put(hostFile, LINE(1) + LINE(2) + LINE(3) + LINE(4));
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(boxFile, "utf8"), LINE(1) + LINE(2) + LINE(3) + LINE(4));

  // Diverged (the box rewrote history after its last sync): the box copy stays, with a warning.
  const rewritten = LINE(7) + LINE(8) + LINE(9) + LINE(10) + LINE(11);
  await put(boxFile, rewritten);
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(boxFile, "utf8"), rewritten);
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2) + LINE(3) + LINE(4), "nor is the host copy overwritten");
  assert.ok(
    f.warnings.some((message) => message.includes("diverged")),
    f.warnings.join("\n")
  );
});

test("a whole-file transcript the box changed since its last sync is kept; one it did not change is replaced", async (t) => {
  const f = await fixture(t);
  const grokHome = join(f.base, "app", "agent-accounts", "grok", "g1", "home");
  const dir = join(grokHome, "sessions", encodeURIComponent(f.cwd), "g-1");
  const request = { agent: "grok" as const, configRoot: grokHome, cwd: f.cwd, sessionRef: "g-1" };
  await put(join(dir, "summary.json"), '{"generated_title":"A"}');
  await f.sync.pushForResume("b1", request, signal());
  // The host's copy moved on, the box's did not: pushed.
  await put(join(dir, "summary.json"), '{"generated_title":"B!"}');
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(f.box.local(join(dir, "summary.json")), "utf8"), '{"generated_title":"B!"}');
  // The box's copy moved on since: kept.
  await put(f.box.local(join(dir, "summary.json")), '{"generated_title":"from the box"}');
  await f.sync.pushForResume("b1", request, signal());
  assert.equal(await readFile(f.box.local(join(dir, "summary.json")), "utf8"), '{"generated_title":"from the box"}');
});

test("a host copy changed behind the mirror cache is mirrored again; overlapping pulls of one file stay consistent", async (t) => {
  const f = await fixture(t);
  const hostFile = join(f.shared, claudeProjectDirName(f.cwd), "s1.jsonl");
  const boxFile = f.box.local(join(f.home, "projects", claudeProjectDirName(f.cwd), "s1.jsonl"));
  const request = { agent: "claude" as const, configRoot: f.home, cwd: f.cwd, sessionRef: "s1" };
  await put(boxFile, LINE(1) + LINE(2));
  await f.sync.pullAfterTurn("b1", request, signal());
  // Something cut the host copy short; the box file did not change.
  await put(hostFile, LINE(1));
  await f.sync.pullAfterTurn("b1", request, signal());
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2), "the cache does not hide a short host copy");

  await put(boxFile, LINE(1) + LINE(2) + LINE(3));
  await Promise.all([1, 2, 3].map(() => f.sync.pullAfterTurn("b1", request, signal())));
  assert.equal(await readFile(hostFile, "utf8"), LINE(1) + LINE(2) + LINE(3));
});
