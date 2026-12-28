import assert from "node:assert/strict";
import { test } from "node:test";
import type { CheckpointFile } from "@orquester/api/agent-chat";
import { buildDiffTree, summarizeDiffStats } from "./diff-tree";

function file(path: string, additions = 1, deletions = 0): CheckpointFile {
  return { path, additions, deletions };
}

test("buildDiffTree rolls stats up through every ancestor", () => {
  const tree = buildDiffTree([file("a/b/one.ts", 3, 1), file("a/c/two.ts", 2, 5)]);
  const root = tree[0];
  assert.ok(root && root.kind === "directory");
  assert.deepEqual(root.stat, { additions: 5, deletions: 6 });
});

test("summarizeDiffStats totals changed lines", () => {
  assert.deepEqual(summarizeDiffStats([file("a", 1, 2), file("b", 3, 4)]), {
    additions: 4,
    deletions: 6
  });
  assert.deepEqual(summarizeDiffStats([]), { additions: 0, deletions: 0 });
});
