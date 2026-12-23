import assert from "node:assert/strict";
import test from "node:test";
import type { GitLogEntry, GitStatusResponse } from "@orquester/api";

import { commitRefs, gitProblem, nextSync, unpushedCommits } from "./sync";

const status = (over: Partial<GitStatusResponse>): GitStatusResponse => ({
  isRepo: true,
  branch: "main",
  detached: false,
  upstream: "origin/main",
  ahead: 0,
  behind: 0,
  lastFetched: null,
  files: [],
  ...over
});
const commit = (sha: string, parents: string[], refs: string[] = []): GitLogEntry => ({
  sha,
  shortSha: sha,
  parents,
  subject: sha,
  body: "",
  authorName: "",
  authorEmail: "",
  date: "",
  refs
});

test("a diverged branch pulls before it pushes", () => {
  assert.deepEqual(nextSync(status({ ahead: 3, behind: 1 })), { op: "pull", label: "Pull 1 commit" });
  assert.deepEqual(nextSync(status({ ahead: 3 })), { op: "push", label: "Push 3 commits" });
  assert.equal(nextSync(status({})).op, "fetch");
});

test("names on a commit are told apart by the branch lists", () => {
  const branches = {
    current: "main",
    local: [
      { name: "main", current: true, ahead: 0, behind: 0 },
      { name: "feature/x", current: false, ahead: 0, behind: 0 }
    ],
    remote: ["origin/main"]
  };
  assert.deepEqual(commitRefs(["v1.0", "origin/main", "feature/x", "main"], branches), [
    { name: "main", kind: "current" },
    { name: "feature/x", kind: "branch" },
    { name: "origin/main", kind: "remote" },
    { name: "v1.0", kind: "tag" }
  ]);
});

test("a merged side branch is unpushed too, and what the upstream reaches is not", () => {
  const log = [commit("m", ["b", "s"]), commit("s", ["a"]), commit("b", ["a"], ["origin/main"]), commit("a", [])];
  assert.deepEqual([...unpushedCommits(log, status({ ahead: 2 }))], ["m", "s"]);
});

test("without the upstream on the page only a straight line is counted", () => {
  const line = [commit("c", ["b"]), commit("b", ["a"]), commit("a", [])];
  assert.deepEqual([...unpushedCommits(line, status({ ahead: 1, behind: 1 }))], ["c"]);
  assert.equal(unpushedCommits([commit("m", ["b", "s"]), ...line], status({ ahead: 2, behind: 1 })).size, 0);
});

test("a refused push says what is missing and offers the pull", () => {
  const rejected = "To /srv/app.git\n ! [rejected]        main -> main (non-fast-forward)\nerror: failed to push some refs to '/srv/app.git'";
  assert.equal(gitProblem(rejected).next, "pull");
});

test("a failure it does not know keeps git's own line", () => {
  assert.deepEqual(gitProblem("warning: something\nfatal: bad object abc123\n"), { title: "bad object abc123" });
});
