/**
 * Checkpoints of a box project: every git command runs in the box (`createBoxGitRunner`), the
 * refs land in the box's repository. The "box" is `localBoxConnection()` over a real temporary
 * repository; the service's own runner is given a PATH without git, so a command that ran here
 * instead of in the box would fail the test.
 */

import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test, { type TestContext } from "node:test";

import { boxPathMapFor, boxToHostPath, type BoxFsDirEntry } from "@orquester/api";
import { boxesStorePath } from "@orquester/config";

import type { BoxConnection } from "../../boxes/contracts.ts";
import { mappedBoxConnection } from "../../boxes/sync/testing.ts";
import { localBoxConnection } from "../../boxes/testing.ts";
import type { CheckpointService } from "../services.ts";
import { createBoxGitRunner, isBoxGone } from "./box-git.ts";
import { checkpointRefForThreadTurn, checkpointRefNamespace } from "./refs.ts";
import { createCheckpointService } from "./service.ts";
import { createTempRepo, refNames, treePaths, type TempRepo } from "./test-support.ts";

/** A project with one commit, and a checkpoint service whose git for `dir` runs in `connection`'s box and nowhere else. */
async function boxProject(
  t: TestContext,
  connection: BoxConnection
): Promise<{ repo: TempRepo; serviceAt: (dir: string) => CheckpointService }> {
  const repo = await createTempRepo();
  t.after(() => repo.cleanup());
  await repo.write("a.txt", "alpha\n");
  await repo.git("add", "a.txt");
  await repo.git("commit", "-q", "-m", "initial");
  const boxRunner = createBoxGitRunner({ connection, path: repo.gitEnv.PATH ?? "/usr/bin:/bin" });
  return {
    repo,
    serviceAt: (dir) =>
      createCheckpointService({
        // Nothing may run here: this PATH has no git.
        gitEnv: { PATH: "/nonexistent", HOME: repo.gitEnv.HOME ?? "/nonexistent" },
        runnerFor: async (cwd) => (cwd === dir ? boxRunner : null)
      })
  };
}

test("a box project's checkpoints are captured and diffed by git in the box", async (t) => {
  const base = localBoxConnection();
  const { repo, serviceAt } = await boxProject(t, base);
  const service = serviceAt(repo.dir);

  const baseline = await service.captureBaseline({ threadId: "t1", cwd: repo.dir, turnId: "turn-1", turnCount: 0 });
  assert.ok(baseline);
  await repo.write("b.txt", "bravo\n");
  const summary = await service.captureTurnEnd({ threadId: "t1", cwd: repo.dir, turnId: "turn-1", assistantMessageId: "m1", turnCount: 1 });
  assert.equal(summary?.status, "ready");
  assert.deepEqual(summary?.files.map((file) => file.path), ["b.txt"]);
  assert.deepEqual(await refNames(repo, checkpointRefNamespace("t1")), [
    `${checkpointRefNamespace("t1")}/turn/0`,
    `${checkpointRefNamespace("t1")}/turn/1`
  ]);
  const diff = await service.readTurnDiff({ threadId: "t1", cwd: repo.dir, fromTurnCount: 0, toTurnCount: 1 });
  assert.match(diff, /\+bravo/);
  // The capture's temp index lived in the box's git dir and is gone.
  const leftovers = (await repo.gitReadOnly("rev-parse", "--git-common-dir")).trim();
  const listed = await base.request("fs.readdir", { path: `${repo.dir}/${leftovers}` });
  assert.deepEqual(listed.filter((entry) => entry.name.startsWith("orq-checkpoint-index-")).map((entry) => entry.name), []);
});

test("a capture in a Windows box names its temporary index by the box's path, also in a linked worktree", async (t) => {
  const paths = boxPathMapFor("win32");
  const connection = mappedBoxConnection({ boxId: "win", boxRoot: "", paths });
  const exec = connection.exec.bind(connection);
  connection.exec = (options) => {
    // As git.exe does: the index path is the box's own, and an absolute path is printed as `C:/…`.
    const index = options.env?.GIT_INDEX_FILE;
    const local = index === undefined ? {} : { GIT_INDEX_FILE: boxToHostPath(paths, index) ?? "/nonexistent/index" };
    const env = { ...options.env, ...local };
    return options.args?.includes("--git-common-dir")
      ? exec({ ...options, env, command: "/bin/sh", args: ["-c", 'git "$@" | sed "s#^/#C:/orq/#"', "sh", ...options.args] })
      : exec({ ...options, env });
  };
  const { repo, serviceAt } = await boxProject(t, connection);
  const linked = `${repo.dir}-linked`;
  await repo.git("worktree", "add", "-q", linked);

  for (const dir of [repo.dir, linked]) {
    const captured = await serviceAt(dir).captureBaseline({ threadId: dir, cwd: dir });
    assert.equal(captured?.status, "ready", captured?.detail);
    assert.deepEqual(await treePaths(repo, checkpointRefForThreadTurn(dir, 0)), ["a.txt"]);
  }
  const listed: BoxFsDirEntry[] = await connection.inner.request("fs.readdir", { path: join(repo.dir, ".git") });
  assert.deepEqual(listed.filter((entry) => entry.name.startsWith("orq-checkpoint-index-")), []);
});

test("an untracked embedded repository of a box project is probed in the box", async (t) => {
  const { repo, serviceAt } = await boxProject(t, localBoxConnection());
  await repo.write("nested/inner.txt", "inner\n");
  await repo.git("-C", "nested", "init", "-q", "-b", "main", ".");

  const captured = await serviceAt(repo.dir).captureBaseline({ threadId: "t1", cwd: repo.dir });
  assert.equal(captured?.status, "ready", captured?.detail);
  assert.deepEqual(await treePaths(repo, checkpointRefForThreadTurn("t1", 0)), ["a.txt"]);
});

test("a box that cannot be reached fails the capture and the delete, and a destroyed one lets the thread go", async (t) => {
  const base = localBoxConnection();
  const { repo, serviceAt } = await boxProject(t, base);
  const service = serviceAt(repo.dir);
  await service.captureBaseline({ threadId: "t1", cwd: repo.dir, turnCount: 0 });

  base.setConnected(false);
  const baseline = await service.captureBaseline({ threadId: "t1", cwd: repo.dir, turnCount: 1 });
  assert.deepEqual([baseline?.status, baseline?.turnCount], ["error", 1]);
  const summary = await service.captureTurnEnd({ threadId: "t1", cwd: repo.dir, turnId: "turn-1", assistantMessageId: null, turnCount: 1 });
  assert.deepEqual([summary?.status, summary?.turnCount], ["error", 1]);
  await assert.rejects(service.deleteThreadRefs({ threadId: "t1", cwd: repo.dir }), /Box is not connected/);

  base.setConnected(true);
  await service.deleteThreadRefs({ threadId: "t1", cwd: repo.dir });
  assert.deepEqual(await refNames(repo, checkpointRefNamespace("t1")), []);

  const unreachable = createCheckpointService({
    gitEnv: repo.gitEnv,
    runnerFor: () => Promise.reject(new Error("Could not reach the project's box")),
    repositoryGone: async (cwd) => cwd === "/destroyed"
  });
  assert.equal((await unreachable.captureBaseline({ threadId: "t1", cwd: repo.dir }))?.status, "error");
  await assert.rejects(unreachable.deleteThreadRefs({ threadId: "t1", cwd: repo.dir }), /Could not reach/);
  await unreachable.deleteThreadRefs({ threadId: "t1", cwd: "/destroyed" });
});

test("a box is gone once its record says destroyed or was pruned, never because boxes.json does not read", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "orq-box-gone-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  assert.equal(await isBoxGone(appdir, "b1"), false);
  const file = boxesStorePath(appdir);
  await mkdir(dirname(file), { recursive: true });
  await writeFile(file, JSON.stringify({ boxes: { b1: { state: "stopped" }, b2: { state: "destroyed" } } }));
  assert.deepEqual(await Promise.all(["b1", "b2", "b3"].map((id) => isBoxGone(appdir, id))), [false, true, true]);
  await writeFile(file, "{");
  assert.equal(await isBoxGone(appdir, "b2"), false);
});
