import test from "node:test";
import assert from "node:assert/strict";

import type { AgentSessionEntry } from "../attention/agent-sessions";

import { agentList } from "./agent-list.logic";

const entry = (id: string, project: string, over: Record<string, unknown> = {}, flaggedAt = "2026-12-23T10:00:00Z"): AgentSessionEntry =>
  ({
    session: { id, projectPath: `/w/${project}`, status: over.status ?? "running" },
    project: { name: project, workspace: "w", path: `/w/${project}` },
    activity: { state: "idle", attention: null, ...over },
    bucket: "idle",
    flaggedAt
  }) as unknown as AgentSessionEntry;

const keys = (ordered: AgentSessionEntry[]) => agentList(ordered).items.map((item) => item.key);

test("agents keep the order given whatever they are doing, a heading over each project that has several", () => {
  const settled = [entry("a", "one"), entry("b", "one"), entry("c", "two")];
  const expected = ["project:/w/one", "a", "b", "c"];
  assert.deepEqual(keys(settled), expected);
  assert.deepEqual(
    keys([entry("a", "one", { state: "working" }), entry("b", "one", { attention: "finished" }), entry("c", "two", { attention: "bell" })]),
    expected
  );
});

test("an agent stopped on the user leaves its place for the waiting list, longest wait first", () => {
  const list = agentList([
    entry("late", "one", { attention: "needs-input" }, "2026-12-23T12:00:00Z"),
    entry("b", "one"),
    entry("early", "two", { state: "waiting" }, "2026-12-23T11:00:00Z")
  ]);
  assert.deepEqual(list.waiting.map((e) => e.session.id), ["early", "late"]);
  assert.deepEqual(list.items.map((item) => item.key), ["project:/w/one", "b"], "the project it left keeps its heading");
});

test("an exited agent waits on nobody", () => {
  assert.equal(agentList([entry("a", "one", { state: "waiting", status: "exited" })]).waiting.length, 0);
});
