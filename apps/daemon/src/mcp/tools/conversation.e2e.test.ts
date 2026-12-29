/** Delegate result delivery through the real reply router and lineage queue.
 * The full review/notify/wait/exchange workflow is owned by ../scenarios.test.ts.
 */

import assert from "node:assert/strict";
import test from "node:test";

import { parseThreadMessage } from "@orquester/api/agent-chat";

import { out, scenarioWorld } from "../testing/scenario-world.ts";

test("a delegate's final reply is its result, delivered to the parent; the delegate is refused merge-back", async () => {
  const w = await scenarioWorld({ projects: { jaspersito: ["orquester"] } });
  try {
    w.host.addChat("claude", { project: w.project("jaspersito/orquester"), title: "Lead", runtimeMode: "full-access" });
    w.host.userTurn("claude", "Split the work.");
    const delegated = await w.uncarded("claude", "create_session", { prompt: "Write the migration.", delegate: true });
    assert.equal(delegated.isError, undefined, JSON.stringify(out(delegated)));
    const task = out(delegated).sessionId as string;
    assert.equal(w.host.tabs.get(task)!.lineage?.relation, "delegate");
    await w.drain();
    const refused = await w.uncarded(task, "merge_back_session", { text: "Here it is." });
    assert.equal(out(refused).code, "INVALID_ARGUMENT");
    assert.match(out(refused).message, /delivered to your parent automatically/);
    w.host.settle("claude", "Delegated.");
    w.host.settle(task, "Migration written: 0042_auth.sql.");
    await w.drain();
    const result = w.host.postsTo("claude");
    assert.equal(result.length, 1);
    assert.match(parseThreadMessage(result[0]!.input)!.body, /0042_auth\.sql/);
  } finally {
    await w.close();
  }
});
