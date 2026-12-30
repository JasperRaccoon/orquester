import assert from "node:assert/strict";
import test from "node:test";
import type { GitStatusResponse } from "@orquester/api";
import { GIT_WORKING_DIFF_DEFAULT_MAX_BYTES, GIT_WORKING_DIFF_MAX_BYTES } from "@orquester/api";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, stat, symlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import {
  GitError,
  GitService,
  GitWatcher,
  passesGitEventFilter,
  workingDiffMaxBytes
} from "./git";

const exec = promisify(execFile);

/** A throwaway directory (removed by the caller's finally) for real-fs cases. */
const tempDir = () => mkdtemp(join(tmpdir(), "orq-git-test-"));

/** A throwaway git repo with one commit (none with `empty`); never the repo this code lives in. */
const tempRepo = async ({ empty = false } = {}): Promise<string> => {
  const dir = await tempDir();
  const git = (...args: string[]) =>
    exec("git", args, { cwd: dir, env: { ...process.env, HOME: dir, GIT_CONFIG_GLOBAL: "/dev/null" } });
  await git("init", "-q", "-b", "main");
  await git("config", "user.email", "test@example.com");
  await git("config", "user.name", "Test");
  await git("config", "commit.gpgsign", "false");
  if (empty) return dir;
  await writeFile(join(dir, "kept.txt"), "one\n");
  await git("add", "-A");
  await git("commit", "-qm", "root");
  return dir;
};

test("a status leaves the index alone, so a git command someone runs meanwhile finds it unlocked", async () => {
  const dir = await tempRepo();
  try {
    // Same content under a new time: a plain `git status` locks the index to note it down.
    await utimes(join(dir, "kept.txt"), new Date(1_000_000), new Date(1_000_000));
    const index = () => readFile(join(dir, ".git", "index"));
    const before = await index();
    const git = new GitService();
    assert.deepEqual((await git.status(dir)).files, []);
    assert.deepEqual(await index(), before);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

/** Strip per-invocation safety options before matching native Git commands. */
const withoutSafetyArgs = (argv: string[]): string[] => {
  let index = 0;
  while (argv[index] === "-c" && /^core\.(fsmonitor|hooksPath)=/.test(argv[index + 1] ?? "")) index += 2;
  return argv.slice(index);
};

/** A GitService whose git invocations are answered by `reply` (their stdout). */
const fakeGit = (reply: (args: string[]) => string) => {
  const calls: string[][] = [];
  const git = new GitService({
    runner: async (_file, argv) => {
      const args = withoutSafetyArgs(argv);
      calls.push(args);
      return { stdout: reply(args), stderr: "" };
    }
  });
  return { git, calls };
};

const nul = (...records: string[]) => records.map((r) => `${r}\0`).join("");

type Deferred = {
  promise: Promise<{ stdout: string; stderr: string }>;
  resolve: () => void;
  reject: (error: Error) => void;
};

const deferred = (): Deferred => {
  let resolve!: () => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<{ stdout: string; stderr: string }>((done, fail) => {
    resolve = () => done({ stdout: "", stderr: "" });
    reject = fail;
  });
  return { promise, resolve, reject };
};

const nextTurn = () => new Promise<void>((resolve) => setImmediate(resolve));

test("status preserves porcelain branch metadata and paths", async () => {
  const { git } = fakeGit(() => nul(
    "# branch.head main",
    "# branch.upstream origin/main",
    "# branch.ab +2 -1",
    "1 .M N... 100644 100644 100644 abc def file with spaces.txt",
    "2 R. N... 100644 100644 100644 abc def R100 renamed file.txt",
    "original file.txt",
    "? untracked.txt"
  ));
  assert.deepEqual(await git.status("/repo"), {
    isRepo: true, branch: "main", detached: false, upstream: "origin/main",
    ahead: 2, behind: 1, lastFetched: null,
    files: [
      { path: "file with spaces.txt", status: "modified", staged: false, unstaged: true },
      { path: "renamed file.txt", oldPath: "original file.txt", status: "renamed", staged: true, unstaged: false },
      { path: "untracked.txt", status: "untracked", staged: false, unstaged: true }
    ]
  });
});

test("status retains its empty state for non-repositories and bare repositories", async (t) => {
  const dir = await tempDir();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const expected = {
    isRepo: false, branch: null, detached: false, upstream: null,
    ahead: 0, behind: 0, lastFetched: null, files: []
  };
  const service = new GitService();
  assert.deepEqual(await service.status(dir), expected);
  await exec("git", ["init", "--bare", "-q", dir]);
  assert.deepEqual(await service.status(dir), expected);
});

test("serializes concurrent git mutations in the same repository", async () => {
  const calls: string[] = [];
  const commands = [deferred(), deferred()];
  const git = new GitService({
    runner: async (_file, _args, options) => {
      calls.push(options.cwd);
      return commands[calls.length - 1].promise;
    }
  });

  const first = git.fetch("/repo");
  await nextTurn();
  const second = git.fetch("/repo");
  await nextTurn();

  assert.deepEqual(calls, ["/repo"]);

  commands[0].resolve();
  await first;
  await nextTurn();
  assert.deepEqual(calls, ["/repo", "/repo"]);

  commands[1].resolve();
  await second;
});

test("allows git mutations in different repositories to run concurrently", async () => {
  const calls: string[] = [];
  const commands = [deferred(), deferred()];
  const git = new GitService({
    runner: async (_file, _args, options) => {
      calls.push(options.cwd);
      return commands[calls.length - 1].promise;
    }
  });

  const first = git.fetch("/repo-a");
  const second = git.fetch("/repo-b");
  await nextTurn();

  assert.deepEqual(calls, ["/repo-a", "/repo-b"]);

  commands[0].resolve();
  commands[1].resolve();
  await Promise.all([first, second]);
});

test("continues a repository queue after an earlier mutation fails", async () => {
  const calls: string[] = [];
  const commands = [deferred(), deferred()];
  const git = new GitService({
    runner: async (_file, _args, options) => {
      calls.push(options.cwd);
      return commands[calls.length - 1].promise;
    }
  });

  const first = git.fetch("/repo");
  await nextTurn();
  const second = git.fetch("/repo");
  await nextTurn();

  commands[0].reject(Object.assign(new Error("fetch failed"), { stderr: "fetch failed" }));
  await assert.rejects(first, /fetch failed/);
  await nextTurn();
  assert.deepEqual(calls, ["/repo", "/repo"]);

  commands[1].resolve();
  await second;
});

test("discard touches only the requested paths, never the rest of the tree", async () => {
  const dir = await tempRepo();
  try {
    await writeFile(join(dir, "kept.txt"), "discard this edit\n");
    await writeFile(join(dir, "unrelated.txt"), "keep this work\n");
    await new GitService().discard(dir, ["kept.txt"]);
    assert.equal(await readFile(join(dir, "kept.txt"), "utf8"), "one\n");
    assert.equal(await readFile(join(dir, "unrelated.txt"), "utf8"), "keep this work\n");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("discard of a folder pathspec covers the entries beneath it", async () => {
  const dir = await tempRepo();
  try {
    await mkdir(join(dir, "src"));
    await writeFile(join(dir, "src/a.txt"), "original\n");
    await exec("git", ["add", "src/a.txt"], { cwd: dir });
    await exec("git", ["commit", "-qm", "source"], { cwd: dir });
    await writeFile(join(dir, "src/a.txt"), "changed\n");
    await writeFile(join(dir, "src/new.txt"), "untracked\n");
    await writeFile(join(dir, "kept.txt"), "unrelated work\n");
    await new GitService().discard(dir, ["src/"]);
    assert.equal(await readFile(join(dir, "src/a.txt"), "utf8"), "original\n");
    await assert.rejects(stat(join(dir, "src/new.txt")), { code: "ENOENT" });
    assert.equal(await readFile(join(dir, "kept.txt"), "utf8"), "unrelated work\n");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("discard fails when git does, instead of reporting success", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  await writeFile(join(dir, "kept.txt"), "still changed\n");
  await writeFile(join(dir, ".git", "index.lock"), ""); // another git is running
  const git = new GitService();
  await assert.rejects(git.discard(dir, ["kept.txt"]), (error: unknown) =>
    error instanceof GitError && error.status === 500 && /index\.lock/.test(error.message));
  await assert.rejects(git.discard(join(dir, ".git"), ["kept.txt"]), GitError, "the status read failed");
});

test("before the first commit, staged files can be unstaged and discarded", async (t) => {
  const dir = await tempRepo({ empty: true });
  t.after(() => rm(dir, { recursive: true, force: true }));
  for (const file of ["a.txt", "b.txt", "[ab].txt"]) await writeFile(join(dir, file), "one\n");
  const git = new GitService();
  const listed = async () => (await git.status(dir)).files.map(({ path, status }) => `${status} ${path}`).sort();

  await git.stage(dir, []);
  await git.unstage(dir, ["[ab].txt"]);
  assert.deepEqual(await listed(), ["added a.txt", "added b.txt", "untracked [ab].txt"]);
  await git.unstage(dir, []);
  assert.deepEqual(await listed(), ["untracked [ab].txt", "untracked a.txt", "untracked b.txt"]);

  await git.stage(dir, ["a.txt", "[ab].txt"]);
  await writeFile(join(dir, "[ab].txt"), "two\n");
  await git.discard(dir, ["[ab].txt", "b.txt"]);
  assert.deepEqual(await listed(), ["added a.txt"]);
  await assert.rejects(stat(join(dir, "[ab].txt")), { code: "ENOENT" });

  // A submodule's own files are not the project's to throw away.
  const module = join(dir, "module");
  await exec("git", ["init", "-q", module]);
  await exec("git", ["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-q", "--allow-empty", "-m", "root"], { cwd: module });
  await writeFile(join(module, "mine.txt"), "one\n");
  await writeFile(join(dir, ".gitmodules"), '[submodule "module"]\n\tpath = module\n\turl = ./module\n');
  await git.stage(dir, []);
  await git.discard(dir, ["module"]);
  assert.deepEqual(await listed(), ["added .gitmodules", "added a.txt", "untracked module/"]);
  await stat(join(module, "mine.txt"));
});

test("a project below the repo's top directory: stage, unstage, diff and discard act on the paths status lists", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = async (...args: string[]) => (await exec("git", args, { cwd: dir })).stdout;
  const site = join(dir, "site");
  await mkdir(site);
  // `[ab].txt` read as a glob would name a.txt too.
  for (const file of ["kept.txt", "a.txt", "[ab].txt"]) await writeFile(join(site, file), "one\n");
  await run("add", "-A");
  await run("commit", "-qm", "site");
  for (const file of ["kept.txt", "site/kept.txt", "site/a.txt", "site/[ab].txt"]) await writeFile(join(dir, file), "two\n");
  await writeFile(join(site, "new.txt"), "untracked\n");
  const git = new GitService();
  const listed = (await git.status(site)).files.map((file) => file.path).sort();
  assert.deepEqual(listed, ["kept.txt", "site/[ab].txt", "site/a.txt", "site/kept.txt", "site/new.txt"]);

  const inProject = (await git.statusInProject(site)).files.map((file) => file.path).sort();
  assert.deepEqual(inProject, ["../kept.txt", "[ab].txt", "a.txt", "kept.txt", "new.txt"]);
  assert.deepEqual((await git.workingDiff(site, 1_000)).untracked, ["site/new.txt"]);
  assert.deepEqual((await git.workingDiffInProject(site, 1_000)).untracked, ["new.txt"]);

  assert.match((await git.diff(site, "kept.txt", {})).diff, /^diff --git a\/kept\.txt /);
  assert.match((await git.diff(site, "site/kept.txt", {})).diff, /^diff --git a\/site\/kept\.txt /);
  assert.match((await git.diff(site, "kept.txt", { relativeTo: "project" })).diff, /^diff --git a\/site\/kept\.txt /);
  assert.match((await git.diff(site, "site/new.txt", {})).diff, /^\+untracked$/m);
  assert.match((await git.diff(site, "new.txt", { relativeTo: "project" })).diff, /^\+untracked$/m);

  await git.stage(site, ["site/[ab].txt", "site/new.txt"]);
  assert.equal(await run("diff", "--cached", "--name-only"), "site/[ab].txt\nsite/new.txt\n");
  await git.unstage(site, ["site/[ab].txt", "site/new.txt"]);
  assert.equal(await run("diff", "--cached", "--name-only"), "");
  await assert.rejects(git.stage(site, [""]), GitError, "an empty path is not the whole tree");

  await git.discard(site, ["kept.txt", "site/[ab].txt", "site/new.txt"]);
  assert.equal(await run("status", "--porcelain"), " M site/a.txt\n M site/kept.txt\n");

  await symlink("/etc/hostname", join(dir, "link"));
  assert.equal((await git.diff(site, "link", {})).diff, "", "an untracked entry outside the project is not read");
});

test("log carries parent hashes for the commit graph", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  const root = (await run("rev-parse", "HEAD")).stdout.trim();
  await run("checkout", "-qb", "feature");
  await run("commit", "--allow-empty", "-qm", "feature");
  const feature = (await run("rev-parse", "HEAD")).stdout.trim();
  await run("checkout", "-q", "main");
  await run("commit", "--allow-empty", "-qm", "main");
  const main = (await run("rev-parse", "HEAD")).stdout.trim();
  await run("merge", "--no-ff", "feature", "-m", "merge");
  await run("tag", "v1");

  const entries = await new GitService().log(dir, {});
  assert.deepEqual(entries[0].parents, [main, feature]);
  assert.deepEqual(entries[0].refs, ["main", "v1"]);
  assert.deepEqual(entries.find((entry) => entry.sha === root)?.parents, []);
});

test("branches report divergence from the upstream and omit remote HEAD aliases", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  await run("branch", "solo");
  await run("checkout", "-qb", "upstream");
  await run("commit", "--allow-empty", "-qm", "remote work");
  await run("remote", "add", "origin", dir);
  await run("update-ref", "refs/remotes/origin/main", "HEAD");
  await run("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main");
  await run("checkout", "-q", "main");
  await run("branch", "-D", "upstream");
  await run("commit", "--allow-empty", "-qm", "local work");
  await run("commit", "--allow-empty", "-qm", "more local work");
  await run("branch", "--set-upstream-to=origin/main", "main");

  const { local, remote, current } = await new GitService().branches(dir);
  assert.equal(current, "main");
  assert.deepEqual(local, [
    { name: "main", current: true, ahead: 2, behind: 1, upstream: "origin/main" },
    { name: "solo", current: false, ahead: 0, behind: 0 }
  ]);
  assert.deepEqual(remote, ["origin/main"]);
});

test("commitDetail reports Unicode renames and binary changes", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  await run("mv", "kept.txt", "näme with ünicode.txt");
  await run("commit", "-qm", "original name");
  await run("mv", "näme with ünicode.txt", "renamed ünicode.txt");
  await writeFile(join(dir, "logo.png"), Buffer.from([0, 1, 2]));
  await run("add", "logo.png");
  await run("commit", "-qm", "rename and binary");

  const detail = await new GitService().commitDetail(dir, "HEAD");
  assert.deepEqual(detail.files, [
    { path: "logo.png", status: "added", additions: 0, deletions: 0, binary: true },
    { path: "renamed ünicode.txt", oldPath: "näme with ünicode.txt", status: "renamed", additions: 0, deletions: 0, binary: false }
  ]);
});

test("a merge commit's files and their diffs are its changes against the first parent", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  await run("checkout", "-qb", "feature");
  await writeFile(join(dir, "new.txt"), "new\n");
  await run("rm", "-q", "kept.txt");
  await run("add", "new.txt");
  await run("commit", "-qm", "feature");
  await run("checkout", "-q", "main");
  await run("merge", "-q", "--no-ff", "feature", "-m", "merge");

  const git = new GitService();
  assert.deepEqual((await git.commitDetail(dir, "HEAD")).files, [
    { path: "kept.txt", status: "deleted", additions: 0, deletions: 1, binary: false },
    { path: "new.txt", status: "added", additions: 1, deletions: 0, binary: false }
  ]);
  assert.match((await git.diff(dir, "new.txt", { commit: "HEAD" })).diff, /^\+new$/m);
});

test("a renamed file's diff is against the file it was", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const site = join(dir, "site");
  await mkdir(site);
  await writeFile(join(site, "old [a].txt"), "1\n2\n3\n4\n");
  await exec("git", ["add", "-A"], { cwd: dir });
  await exec("git", ["commit", "-qm", "site"], { cwd: dir });
  await exec("git", ["mv", "old [a].txt", "new.txt"], { cwd: site });
  await writeFile(join(site, "new.txt"), "1\n2\n3\n4\n5\n");
  await exec("git", ["add", "-A"], { cwd: dir });

  const git = new GitService();
  const renamed = async (file: string, opts: Parameters<GitService["diff"]>[2]) => {
    const { diff } = await git.diff(site, file, opts);
    assert.match(diff, /^rename from site\/old \[a\]\.txt$/m);
    assert.deepEqual(diff.match(/^[+-](?![+-]).*$/gm), ["+5"]);
  };
  await renamed("site/new.txt", { staged: true });
  await renamed("new.txt", { staged: true, relativeTo: "project" });
  await exec("git", ["commit", "-qm", "rename"], { cwd: dir });
  await renamed("site/new.txt", { commit: "HEAD" });
});

test("a copied file's diff is against the file it came from, and discarding it leaves that file's changes", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  await run("config", "diff.renames", "copies");
  await writeFile(join(dir, "source.txt"), "1\n2\n3\n4\n");
  await run("add", "-A");
  await run("commit", "-qm", "source");
  await writeFile(join(dir, "copy.txt"), "1\n2\n3\n4\n5\n");
  await writeFile(join(dir, "source.txt"), "1\n2\n3\n4\nsource\n");
  await run("add", "-A");

  const git = new GitService();
  const copied = async (opts: Parameters<GitService["diff"]>[2]) => {
    const { diff } = await git.diff(dir, "copy.txt", opts);
    assert.match(diff, /^copy from source\.txt$/m);
    assert.deepEqual(diff.match(/^[+-](?![+-]).*$/gm), ["+5"]);
  };
  await copied({ staged: true });
  await run("commit", "-qm", "copy");
  await copied({ commit: "HEAD" });

  await run("reset", "-q", "--soft", "HEAD^");
  await git.discard(dir, ["copy.txt"]);
  assert.deepEqual((await git.status(dir)).files.map((file) => file.path), ["source.txt"]);
});

test("a commit's files and their diffs do not follow the user's diff.relative", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const run = (...args: string[]) => exec("git", args, { cwd: dir });
  const site = join(dir, "site");
  await mkdir(site);
  await writeFile(join(site, "page.txt"), "one\n");
  await writeFile(join(dir, "kept.txt"), "two\n");
  await run("add", "-A");
  await run("commit", "-qm", "site");
  await run("config", "diff.relative", "true");

  const git = new GitService();
  assert.deepEqual((await git.commitDetail(site, "HEAD")).files, [
    { path: "kept.txt", status: "modified", additions: 1, deletions: 1, binary: false },
    { path: "site/page.txt", status: "added", additions: 1, deletions: 0, binary: false }
  ]);
  assert.match((await git.diff(site, "kept.txt", { commit: "HEAD" })).diff, /^\+two$/m);
});

test("stash list returns newest first with branch and named or default message", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const date = "2026-08-16T17:13:07+02:00";
  const run = (...args: string[]) => exec("git", args, { cwd: dir, env: { ...process.env, GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date } });
  const root = (await run("rev-parse", "--short", "HEAD")).stdout.trim();
  await writeFile(join(dir, "kept.txt"), "unnamed work\n");
  await run("stash", "push");
  const first = (await run("rev-parse", "refs/stash")).stdout.trim();
  await run("checkout", "-qb", "feature");
  await writeFile(join(dir, "kept.txt"), "named work\n");
  await run("stash", "push", "-m", "work in progress");
  const second = (await run("rev-parse", "refs/stash")).stdout.trim();

  const entries = await new GitService().stashList(dir);
  assert.deepEqual(entries, [
    { index: 0, sha: second, branch: "feature", message: "work in progress", date },
    { index: 1, sha: first, branch: "main", message: `${root} root`, date }
  ]);
});

test("stash mutations reject invalid index or missing identity before invoking git", async () => {
  const { git, calls } = fakeGit(() => "");
  for (const index of [-1, 1.5]) {
    await assert.rejects(git.stashApply("/repo", index, "sha"), (error: unknown) =>
      error instanceof GitError && error.status === 400);
  }
  await assert.rejects(git.stashApply("/repo", 0, ""), (error: unknown) =>
    error instanceof GitError && error.status === 400);
  assert.equal(calls.length, 0);
});

test("a stash op refuses (409) when the index no longer resolves at all", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  await assert.rejects(new GitService().stashDrop(dir, 9, "old-sha"), (error: unknown) =>
    error instanceof GitError && error.status === 409);
});

test("watcher polls only while subscribed, and only emits on a real change", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let files: string[] = [];
  const status = () => ({ isRepo: true, files: files.map((path) => ({ path })) }) as unknown as GitStatusResponse;
  let reads = 0;
  const git = { status: async () => { reads += 1; return status(); }, contentStamp: async () => "" } as unknown as GitService;

  const seen: string[][] = [];
  const watcher = new GitWatcher(git, (_path, s) => seen.push(s.files.map((f) => f.path)));
  t.after(() => watcher.stop());
  const settle = async () => { t.mock.timers.tick(2_000); await nextTurn(); };

  watcher.subscribe("/repo");
  watcher.subscribe("/repo"); // a second client shares the one loop
  await settle();
  assert.deepEqual(seen, [], "an unchanged repo stays silent (the first read only seeds)");

  files = ["a.txt"];
  await settle();
  assert.deepEqual(seen, [["a.txt"]], "one emit per actual change");
  await settle();
  assert.equal(seen.length, 1, "no repeat emits while the status holds still");

  watcher.unsubscribe("/repo");
  files = ["a.txt", "b.txt"];
  await settle();
  assert.equal(seen.length, 2, "one remaining subscriber keeps the loop alive");

  watcher.unsubscribe("/repo");
  const readsAtStop = reads;
  files = ["a.txt", "b.txt", "c.txt"];
  await settle();
  assert.equal(reads, readsAtStop, "the last unsubscribe stops polling entirely");
  assert.equal(seen.length, 2);
  watcher.stop();
});

test("watcher emits on recovery what changed while the status read failed", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let files: string[] | null = ["a.txt"];
  const git = {
    status: async () => {
      if (!files) throw new GitError(409, "box unreachable");
      return { isRepo: true, files: files.map((path) => ({ path })) };
    },
    contentStamp: async () => ""
  } as unknown as GitService;
  const seen: string[][] = [];
  const watcher = new GitWatcher(git, (_path, s) => seen.push(s.files.map((f) => f.path)));
  t.after(() => watcher.stop());
  const settle = async () => { t.mock.timers.tick(2_000); await nextTurn(); };

  watcher.subscribe("/repo");
  await settle();
  files = null;
  await settle();
  files = ["a.txt"];
  await settle();
  assert.deepEqual(seen, [], "nothing changed meanwhile");
  files = null;
  await settle();
  files = ["b.txt"];
  await settle();
  assert.deepEqual(seen, [["b.txt"]]);

  files = null;
  watcher.subscribe("/unread"); // its first read fails
  await settle();
  watcher.unsubscribe("/repo");
  files = ["c.txt"];
  await settle();
  assert.deepEqual(seen, [["b.txt"], ["c.txt"]], "with no baseline, recovery emits");
});

test("watcher emits when a changed file is written again", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const site = join(dir, "site");
  await mkdir(site);
  await writeFile(join(dir, "kept.txt"), "two\n");

  const service = new GitService();
  let stamps = 0;
  let stamped!: () => void;
  const settled = async (count: number) => {
    while (stamps < count) await new Promise<void>((resolve) => { stamped = resolve; });
    await nextTurn();
  };
  const seen: string[][] = [];
  const watcher = new GitWatcher(
    {
      status: (cwd) => service.status(cwd),
      contentStamp: async (cwd, files) => {
        const stamp = await service.contentStamp(cwd, files);
        stamps += 1;
        stamped?.();
        return stamp;
      }
    },
    (_path, s) => seen.push(s.files.map((f) => f.path))
  );
  t.after(() => watcher.stop());

  watcher.subscribe(site); // below the repo's top directory
  await settled(1);
  t.mock.timers.tick(2_000);
  await settled(2);
  assert.deepEqual(seen, [], "nothing was written");
  await writeFile(join(dir, "kept.txt"), "three\n");
  await utimes(join(dir, "kept.txt"), new Date(0), new Date(0));
  t.mock.timers.tick(2_000);
  await settled(3);
  assert.deepEqual(seen, [["kept.txt"]]);
});

test("a project's content stamp follows it into its own repository", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const site = join(dir, "site");
  await mkdir(site);
  await writeFile(join(site, "a.txt"), "a\n");
  const git = new GitService();
  const stamp = async () => git.contentStamp(site, (await git.status(site)).files);
  assert.notEqual(await stamp(), "");

  await exec("git", ["init", "-q"], { cwd: site });
  await stamp();
  assert.notEqual(await stamp(), "", "read below the new top directory");
});

test("a content stamp covers every changed file, past the hundredth too", async (t) => {
  const dir = await tempRepo();
  t.after(() => rm(dir, { recursive: true, force: true }));
  const names = Array.from({ length: 101 }, (_, i) => `f${String(i).padStart(3, "0")}.txt`);
  await Promise.all(names.map((name) => writeFile(join(dir, name), "")));
  const git = new GitService();
  const { files } = await git.status(dir);
  assert.equal(files.at(-1)?.path, "f100.txt");
  const before = await git.contentStamp(dir, files);
  await utimes(join(dir, "f100.txt"), new Date(0), new Date(0));
  assert.notEqual(await git.contentStamp(dir, files), before);
});

test("the /events filter routes by event TYPE, not by a substring of the payload", () => {
  const event = (type: string, payload: unknown) =>
    JSON.stringify({ id: "1", channel: "projects", type, createdAt: "now", payload });

  const change = event("project.git.changed", { path: "/ws/proj", status: {} });
  assert.equal(passesGitEventFilter(change, "/ws/proj"), true, "the subscriber gets it");
  assert.equal(passesGitEventFilter(change, "/ws/other"), false, "another project's does not");
  assert.equal(passesGitEventFilter(change, null), false, "an unscoped stream does not");

  // The regression: an UNRELATED event whose payload merely quotes the literal.
  // As an object key it stays unescaped in the JSON, so the substring test alone would match.
  const echo = event("session.output", { "project.git.changed": 1 });
  assert.equal(passesGitEventFilter(echo, null), true, "must not be swallowed on a plain stream");
  assert.equal(passesGitEventFilter(echo, "/ws/proj"), true, "…nor on a scoped one");

  assert.equal(passesGitEventFilter(event("daemon.heartbeat", {}), null), true);
  assert.equal(passesGitEventFilter('{"project.git.changed" oops', null), true, "unparseable → deliver");
});

test("watcher ignores a lastFetched-only change (the background auto-fetch)", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let lastFetched = "2026-08-16T10:00:00.000Z";
  const git = {
    status: async () =>
      ({ isRepo: true, files: [], lastFetched }) as unknown as GitStatusResponse,
    contentStamp: async () => ""
  } as unknown as GitService;
  const seen: number[] = [];
  const watcher = new GitWatcher(git, () => seen.push(1));
  t.after(() => watcher.stop());
  const settle = async () => { t.mock.timers.tick(2_000); await nextTurn(); };

  watcher.subscribe("/repo");
  await settle();
  lastFetched = "2026-08-16T10:01:00.000Z"; // a fetch touched .git/FETCH_HEAD
  await settle();
  assert.deepEqual(seen, [], "a new FETCH_HEAD mtime alone is not a working-tree change");
  watcher.stop();
});

// --- Untracked-diff synthesis: real filesystem, no repo mutation --------------

test("an untracked SYMLINK renders as its target string, never the target's bytes", async () => {
  const dir = await tempDir();
  try {
    const secret = join(dir, "secret.txt");
    await writeFile(secret, "TOP-SECRET-HOST-CONTENT\n");
    await symlink(secret, join(dir, "link.txt"));
    // `git diff` is empty for an untracked path; status reports it as "??".
    const { git } = fakeGit((args) => (args[0] === "status" ? nul("?? link.txt") : ""));

    const { diff, binary } = await git.diff(dir, "link.txt", {});
    assert.doesNotMatch(diff, /TOP-SECRET-HOST-CONTENT/, "the link must never be followed");
    assert.equal(binary, false);
    assert.match(diff, /new file mode 120000/, "a symlink is a 120000 blob, not a regular file");
    assert.ok(diff.endsWith(`\n@@ -0,0 +1 @@\n+${secret}\n\\ No newline at end of file\n`), diff);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("an untracked file reached through a symlinked PARENT is refused", async () => {
  const outside = await tempDir();
  const dir = await tempDir();
  try {
    await writeFile(join(outside, "host.txt"), "OUTSIDE\n");
    await symlink(outside, join(dir, "elsewhere"));
    const { git } = fakeGit((args) => (args[0] === "status" ? nul("?? elsewhere/host.txt") : ""));
    const { diff } = await git.diff(dir, "elsewhere/host.txt", {});
    assert.equal(diff, "", "the realpath guard rejects a file outside the repo");
  } finally {
    await rm(dir, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

test("an ordinary untracked file still renders as a new-file patch", async () => {
  const dir = await tempDir();
  try {
    await writeFile(join(dir, "new.txt"), "one\ntwo\n");
    const { git } = fakeGit((args) => (args[0] === "status" ? nul("?? new.txt") : ""));
    const { diff } = await git.diff(dir, "new.txt", {});
    assert.match(diff, /new file mode 100644/);
    assert.match(diff, /@@ -0,0 \+1,2 @@\n\+one\n\+two/);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// --- Discard: real git, in a throwaway repo -----------------------------------

test("discarding a rename restores BOTH halves (real git, throwaway repo)", async () => {
  const dir = await tempRepo();
  try {
    const git = new GitService();
    await exec("git", ["mv", "kept.txt", "moved.txt"], { cwd: dir });
    await writeFile(join(dir, "extra untracked.txt"), "junk\n");

    // The UI sends the path the changes list shows — the NEW one.
    await git.discard(dir, ["moved.txt", "extra untracked.txt"]);

    const { stdout } = await exec("git", ["status", "--porcelain"], { cwd: dir });
    assert.equal(stdout.trim(), "", `working tree should be clean, got:\n${stdout}`);
    const { stdout: files } = await exec("git", ["ls-files"], { cwd: dir });
    assert.equal(files.trim(), "kept.txt", "the rename's ORIGINAL path must come back");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("a stash sha mismatch is a 409 against real git, and drops nothing", async () => {
  const dir = await tempRepo();
  try {
    const git = new GitService();
    await writeFile(join(dir, "kept.txt"), "changed\n");
    await git.stashCreate(dir, { message: "first" });
    const [stash] = await git.stashList(dir);

    await assert.rejects(git.stashDrop(dir, stash.index, `${"0".repeat(40)}`), (error: unknown) => {
      assert.equal((error as GitError).status, 409);
      return true;
    });
    assert.equal((await git.stashList(dir)).length, 1, "a stale drop must not destroy a stash");

    await git.stashDrop(dir, stash.index, stash.sha);
    assert.equal((await git.stashList(dir)).length, 0, "the matching sha still works");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

// --- Working diff (a saved prompt's {diff}) -------------------------------------

test("workingDiffMaxBytes parses an integer, defaults, and clamps", () => {
  assert.equal(workingDiffMaxBytes(undefined), 65_536);
  assert.equal(workingDiffMaxBytes(""), 65_536);
  assert.equal(workingDiffMaxBytes("lots"), 65_536);
  assert.equal(workingDiffMaxBytes(Number.NaN), 65_536);
  assert.equal(workingDiffMaxBytes("1000"), 1000);
  assert.equal(workingDiffMaxBytes("1000.9"), 1000);
  assert.equal(workingDiffMaxBytes(1000.9), 1000);
  assert.equal(workingDiffMaxBytes("0"), 1);
  assert.equal(workingDiffMaxBytes("-5"), 1);
  assert.equal(workingDiffMaxBytes(String(524_288 + 1)), 524_288);
  assert.equal(workingDiffMaxBytes(Number.POSITIVE_INFINITY), 524_288);
});

test("status failures preserve uncapped overflow and native error details", async () => {
  for (const [failure, message] of [
    [Object.assign(new Error("stdout maxBuffer length exceeded"), {
      code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER", stdout: "partial", stderr: ""
    }), "stdout maxBuffer length exceeded"],
    [Object.assign(new Error("status failed"), {
      code: 128, stderr: "fatal: unable to read index"
    }), "fatal: unable to read index"]
  ] as const) {
    const git = new GitService({
      runner: async (_file, args) => {
        if (withoutSafetyArgs(args)[0] === "rev-parse") return { stdout: "true\n", stderr: "" };
        throw failure;
      }
    });
    await assert.rejects(git.status("/repo"), (error: unknown) => {
      assert.ok(error instanceof GitError);
      assert.equal(error.status, 500);
      assert.equal(error.message, message);
      return true;
    });
  }
});

test("working diff of a directory that is not a repo is isRepo:false, never an error", async (t) => {
  const dir = await tempDir();
  try {
    const inside = await exec("git", ["rev-parse", "--is-inside-work-tree"], { cwd: dir }).then(
      () => true,
      () => false
    );
    if (inside) {
      t.skip("the temp dir is itself inside a git work tree on this machine");
      return;
    }
    assert.deepEqual(await new GitService().workingDiff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES), {
      isRepo: false,
      diff: "",
      truncated: false,
      untracked: []
    });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff of a clean repo is an empty patch with nothing untracked", async () => {
  const dir = await tempRepo();
  try {
    assert.deepEqual(await new GitService().workingDiff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES), {
      isRepo: true,
      diff: "",
      truncated: false,
      untracked: []
    });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff: staged and unstaged changes in ONE patch against HEAD; untracked files listed, not patched", async () => {
  const dir = await tempRepo();
  try {
    const git = (...args: string[]) => exec("git", args, { cwd: dir });
    await writeFile(join(dir, "gone.txt"), "doomed\n");
    await git("add", "gone.txt");
    await git("commit", "-qm", "second");

    await writeFile(join(dir, "kept.txt"), "one\nunstaged edit\n"); // unstaged
    await git("rm", "-q", "gone.txt"); // staged deletion
    await writeFile(join(dir, "staged.txt"), "brand new\n");
    await git("add", "staged.txt"); // staged add…
    await writeFile(join(dir, "staged.txt"), "brand new\nedited after staging\n"); // …then edited again
    await mkdir(join(dir, "notes"));
    await writeFile(join(dir, "notes", "todo.md"), "untracked\n");
    await writeFile(join(dir, ".gitignore"), "*.log\n");
    await writeFile(join(dir, "debug.log"), "ignored\n");

    const result = await new GitService().workingDiff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES);
    assert.equal(result.isRepo, true);
    assert.equal(result.truncated, false);
    assert.match(result.diff, /^diff --git a\/kept\.txt b\/kept\.txt$/m);
    assert.match(result.diff, /^\+unstaged edit$/m);
    assert.match(result.diff, /^deleted file mode 100644$/m);
    assert.match(result.diff, /^-doomed$/m);
    // One entry for staged.txt, carrying the working tree's content — staged and
    // unstaged together, never twice.
    assert.equal(result.diff.match(/^diff --git a\/staged\.txt b\/staged\.txt$/gm)?.length, 1);
    assert.match(result.diff, /^@@ -0,0 \+1,2 @@\n\+brand new\n\+edited after staging$/m);
    assert.doesNotMatch(result.diff, /todo\.md|debug\.log/, "untracked files are listed, not patched");
    assert.deepEqual([...result.untracked].sort(), [".gitignore", "notes/todo.md"], "ignored files are left out");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff before the first commit is against the empty tree", async () => {
  const dir = await tempDir();
  try {
    const git = (...args: string[]) =>
      exec("git", args, { cwd: dir, env: { ...process.env, HOME: dir, GIT_CONFIG_GLOBAL: "/dev/null" } });
    await git("init", "-q", "-b", "main");
    await writeFile(join(dir, "a.txt"), "one\n");
    await git("add", "a.txt");
    await writeFile(join(dir, "a.txt"), "one\ntwo\n");
    await writeFile(join(dir, "b.txt"), "not added\n");

    const result = await new GitService().workingDiff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES);
    assert.equal(result.isRepo, true);
    assert.equal(result.truncated, false);
    assert.match(result.diff, /^diff --git a\/a\.txt b\/a\.txt\nnew file mode 100644$/m);
    assert.match(result.diff, /^@@ -0,0 \+1,2 @@\n\+one\n\+two$/m, "the working tree's content, whole");
    assert.deepEqual(result.untracked, ["b.txt"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff cuts a long patch at the last whole line within maxBytes, never mid-character", async () => {
  const dir = await tempRepo();
  try {
    // Multi-byte text, so a plain byte cut would land inside a character.
    const lines = Array.from({ length: 400 }, (_, i) => `línea ${i} — ünïcödé ✓`);
    await writeFile(join(dir, "kept.txt"), `${lines.join("\n")}\n`);
    const git = new GitService();
    const whole = await git.workingDiff(dir, GIT_WORKING_DIFF_MAX_BYTES);
    assert.equal(whole.truncated, false);
    const wholeBytes = Buffer.byteLength(whole.diff);

    for (const maxBytes of [1, 1000, 1001, 1002, 1003, 4096, wholeBytes - 1]) {
      const cut = await git.workingDiff(dir, maxBytes);
      assert.equal(cut.truncated, true, `${maxBytes}: truncated`);
      assert.ok(Buffer.byteLength(cut.diff) <= maxBytes, `${maxBytes}: within the cap`);
      assert.ok(whole.diff.startsWith(cut.diff), `${maxBytes}: a prefix of the whole patch`);
      assert.ok(cut.diff === "" || cut.diff.endsWith("\n"), `${maxBytes}: ends on a line boundary`);
      assert.ok(!cut.diff.includes("�"), `${maxBytes}: no broken character`);
      // Nothing that would have fit was left out: the next line would not have.
      const next = whole.diff.slice(cut.diff.length).split("\n")[0] ?? "";
      assert.ok(Buffer.byteLength(cut.diff) + Buffer.byteLength(next) + 1 > maxBytes, `${maxBytes}: kept all that fits`);
    }
    // Exactly its own size fits whole.
    assert.deepEqual(await git.workingDiff(dir, wholeBytes), whole);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff stops git once a huge patch has written enough, and still cuts cleanly", async () => {
  const dir = await tempRepo();
  try {
    // Well past the read floor (default cap + 1), so node really does kill git.
    const big = Array.from({ length: 12_000 }, (_, i) => `line ${i} ${"x".repeat(40)}`).join("\n");
    await writeFile(join(dir, "kept.txt"), `${big}\n`);
    const git = new GitService();
    const whole = await git.workingDiff(dir, GIT_WORKING_DIFF_MAX_BYTES);
    assert.ok(Buffer.byteLength(whole.diff) > GIT_WORKING_DIFF_DEFAULT_MAX_BYTES * 2, "the fixture is big enough");

    const cut = await git.workingDiff(dir, 10_000);
    assert.equal(cut.truncated, true);
    assert.ok(Buffer.byteLength(cut.diff) <= 10_000);
    assert.ok(cut.diff.endsWith("\n"));
    assert.ok(whole.diff.startsWith(cut.diff), "a clean prefix of the whole patch");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff of a project inside a larger checkout stays within the project", async () => {
  const dir = await tempRepo();
  try {
    const git = (...args: string[]) => exec("git", args, { cwd: dir });
    await mkdir(join(dir, "site"));
    await writeFile(join(dir, "site", "page.txt"), "v1\n");
    await git("add", "site/page.txt");
    await git("commit", "-qm", "site");

    await writeFile(join(dir, "kept.txt"), "outside the project\n");
    await writeFile(join(dir, "stray.txt"), "untracked, outside\n");
    await writeFile(join(dir, "site", "page.txt"), "v2\n");
    await writeFile(join(dir, "site", "new.txt"), "untracked, inside\n");

    const result = await new GitService().workingDiff(join(dir, "site"), GIT_WORKING_DIFF_DEFAULT_MAX_BYTES);
    assert.match(result.diff, /^diff --git a\/site\/page\.txt b\/site\/page\.txt$/m, "paths stay repo-relative");
    assert.doesNotMatch(result.diff, /kept\.txt|outside the project/, "nothing outside the project");
    assert.deepEqual(result.untracked, ["site/new.txt"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("working diff ignores the user's own diff config: no quoting, a/ b/ prefixes, repo-relative paths", async () => {
  const dir = await tempRepo();
  try {
    const git = (...args: string[]) => exec("git", args, { cwd: dir });
    await mkdir(join(dir, "site"));
    await writeFile(join(dir, "site", "naïve-café.txt"), "v1\n");
    await git("add", "-A");
    await git("commit", "-qm", "site");
    // Every setting that reshapes a patch's headers, set the hostile way.
    for (const [key, value] of [
      ["core.quotePath", "true"],
      ["diff.noprefix", "true"],
      ["diff.mnemonicPrefix", "true"],
      ["diff.relative", "true"]
    ]) {
      await git("config", key, value);
    }
    await writeFile(join(dir, "site", "naïve-café.txt"), "v2\n");
    await writeFile(join(dir, "site", "新しい.txt"), "untracked\n");

    const result = await new GitService().workingDiff(join(dir, "site"), GIT_WORKING_DIFF_DEFAULT_MAX_BYTES);
    assert.doesNotMatch(result.diff, /\\303/, "no C-quoted bytes");
    assert.match(result.diff, /^diff --git a\/site\/naïve-café\.txt b\/site\/naïve-café\.txt$/m);
    assert.match(result.diff, /^--- a\/site\/naïve-café\.txt\n\+\+\+ b\/site\/naïve-café\.txt$/m);
    assert.deepEqual(result.untracked, ["site/新しい.txt"]);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("a repo's own fsmonitor command and post-index-change hook never run on the daemon's reads; commit hooks still do", async () => {
  const dir = await tempRepo();
  try {
    const git = (...args: string[]) => exec("git", args, { cwd: dir, env: { ...process.env, HOME: dir, GIT_CONFIG_GLOBAL: "/dev/null" } });
    const marker = (name: string) => join(dir, ".git", `ran-${name}`);
    const script = (path: string, name: string) => writeFile(path, `#!/bin/sh\ntouch '${marker(name)}'\n`, { mode: 0o755 });
    // What a hostile write into .git/ (config, hooks) would plant.
    await script(join(dir, ".git", "fsmonitor.sh"), "fsmonitor");
    await git("config", "core.fsmonitor", join(dir, ".git", "fsmonitor.sh"));
    await script(join(dir, ".git", "hooks", "post-index-change"), "post-index-change");
    await script(join(dir, ".git", "hooks", "pre-commit"), "pre-commit");
    await utimes(join(dir, "kept.txt"), new Date(0), new Date(0));
    await writeFile(join(dir, "new.txt"), "untracked\n");

    const service = new GitService();
    await service.status(dir);
    await service.diff(dir, "kept.txt", {});
    await service.log(dir, {});
    await service.workingDiff(dir, GIT_WORKING_DIFF_DEFAULT_MAX_BYTES);
    await service.branches(dir);
    for (const name of ["fsmonitor", "post-index-change"]) {
      await assert.rejects(stat(marker(name)), { code: "ENOENT" }, `${name} ran on a read`);
    }

    // The user's own commit keeps the repo's hooks (and still no fsmonitor).
    await writeFile(join(dir, "kept.txt"), "two\n");
    await service.stage(dir, ["kept.txt"]);
    const committed = await service.commit(dir, "two");
    assert.equal(committed.ok, true);
    await stat(marker("pre-commit"));
    await assert.rejects(stat(marker("fsmonitor")), { code: "ENOENT" });

    // Sanity: a plain git in the same repo does run what was planted.
    await writeFile(join(dir, "kept.txt"), "three\n");
    await git("status");
    await stat(marker("fsmonitor"));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
