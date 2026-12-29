import test from "node:test";
import assert from "node:assert/strict";
import type { PendingApproval, ThreadItem } from "@orquester/api/agent-chat";

import { diffLineTones, resolveApprovalDetail } from "./approval-detail.ts";

/**
 * Fixture-shaped: the activity is exactly what `derivePendingRequests` and the
 * slimming allow-list put on the wire — `toolUseId`, `changedFiles`,
 * `detail`, `itemType` on an `item.started` row.
 */
function activity(payload: Record<string, unknown>, overrides: Partial<ThreadItem> = {}): ThreadItem {
  return {
    kind: "activity",
    id: "act-1",
    tone: "info",
    activityKind: "item.started",
    summary: "Editing ui-hello.txt",
    payload,
    turnId: "turn-1",
    createdAt: "2026-09-21T10:00:00.000Z",
    updatedAt: "2026-09-21T10:00:00.000Z",
    ...overrides
  } as ThreadItem;
}

function approval(overrides: Partial<PendingApproval> = {}): PendingApproval {
  return {
    requestId: "req-1",
    requestKind: "file-change",
    createdAt: "2026-09-21T10:00:01.000Z",
    ...overrides
  };
}

const DIFF = "--- a/ui-hello.txt\n+++ b/ui-hello.txt\n@@ -0,0 +1 @@\n+hello from the agent";

test("the request's own detail wins and is marked as such", () => {
  const resolved = resolveApprovalDetail(approval({ detail: DIFF, toolUseId: "call-1" }), [
    activity({ toolUseId: "call-1", changedFiles: ["stale.txt"], detail: "stale detail" })
  ]);
  assert.equal(resolved.text, DIFF);
  assert.equal(resolved.isDiff, true);
});

test("a removed '-- x' line makes the detail a diff, a file header or a bare '---' alone does not", () => {
  const isDiff = (detail: string) => resolveApprovalDetail(approval({ detail })).isDiff;
  assert.equal(isDiff("schema.sql\n--- drop the old index"), true);
  assert.equal(isDiff("--- a/schema.sql\n+++ b/schema.sql"), false);
  assert.equal(isDiff("cat > app.yaml <<EOF\n---\nname: app\nEOF"), false);
});

test("with no detail, the card joins the gated tool call by toolUseId", () => {
  const entries = [
    activity({ toolUseId: "call-other", changedFiles: ["nope.txt"] }, { id: "a0" }),
    activity({
      itemType: "file_change",
      toolUseId: "call-1",
      changedFiles: ["src/ui-hello.txt"],
      detail: DIFF
    })
  ];
  const resolved = resolveApprovalDetail(approval({ toolUseId: "call-1" }), entries);
  assert.match(resolved.text ?? "", /src\/ui-hello\.txt/, "the path must be shown");
  assert.match(resolved.text ?? "", /\+hello from the agent/, "the diff must be shown");
  assert.equal(resolved.isDiff, true);
});

test("the path list alone is enough when the item carries no diff", () => {
  const entries = [activity({ toolUseId: "call-1", changedFiles: ["a.txt", "b.txt"] })];
  const resolved = resolveApprovalDetail(approval({ toolUseId: "call-1" }), entries);
  assert.equal(resolved.text, "a.txt\nb.txt");
  assert.equal(resolved.isDiff, false);
});

test("the join is by id only — a second write in flight is never guessed at", () => {
  // Showing one path while approving another is worse than showing nothing.
  const entries = [
    activity({ toolUseId: "call-a", changedFiles: ["a.txt"] }, { id: "a" }),
    activity({ toolUseId: "call-b", changedFiles: ["b.txt"] }, { id: "b" })
  ];
  assert.equal(resolveApprovalDetail(approval(), entries).text, null);
});

test("the newest activity wins when a tool id is reused across updates", () => {
  const entries = [
    activity({ toolUseId: "call-1", changedFiles: ["old.txt"] }, { id: "old" }),
    activity({ toolUseId: "call-1", changedFiles: ["new.txt"] }, { id: "new" })
  ];
  assert.equal(resolveApprovalDetail(approval({ toolUseId: "call-1" }), entries).text, "new.txt");
});

test("a command payload is used when there are no changed files", () => {
  const entries = [activity({ toolUseId: "call-1", command: "git apply patch.diff" })];
  assert.equal(
    resolveApprovalDetail(approval({ toolUseId: "call-1" }), entries).text,
    "git apply patch.diff"
  );
});

test("a missing or malformed payload never throws", () => {
  for (const payload of [null, "text", 42, undefined]) {
    const entries = [activity({}, { payload } as Partial<ThreadItem>)];
    assert.equal(resolveApprovalDetail(approval({ toolUseId: "call-1" }), entries).text, null);
  }
  assert.equal(resolveApprovalDetail(approval({ toolUseId: "call-1" })).text, null);
});

test("a changed line whose text starts with -- or ++ is a change, not a file header", () => {
  const file = ["--- a/q.sql", "+++ b/q.sql", "@@ -1,4 +1,3 @@", " select 1", "--- keep this guard", "----", "-old", "+++ x", "+new"];
  const tones = ["meta", "meta", "meta", "context", "removed", "removed", "removed", "added", "added"];
  // The second file's header follows the first one's last counted line.
  assert.deepEqual(diffLineTones([...file, ...file].join("\n")), [...tones, ...tones]);
  // Without a hunk header only a `---`/`+++` pair is one.
  assert.deepEqual(diffLineTones("--- a/x\n+++ b/x\n--- note\n+y"), ["meta", "meta", "removed", "added"]);
});
