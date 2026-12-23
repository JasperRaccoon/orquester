import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { Workflow } from "@orquester/api";

import { node, sequentialIds, workflow } from "../../../lib/workflows/testing.ts";
import { applyStarter, offersStarters } from "./StartHere.tsx";

const manual = () => node("t", "trigger.manual", {}, { name: "Manual" });

describe("starters", () => {
  it("are offered only while the draft holds nothing they would replace", () => {
    const offered = (...nodes: Workflow["nodes"]) => offersStarters(workflow(nodes));
    assert.equal(offered(), true);
    assert.equal(offered(manual(), node("n", "note", { text: "Ask Ana" })), true);
    assert.equal(offered(node("t", "trigger.schedule", {}, { name: "Schedule" })), false);
    assert.equal(offered(node("t", "trigger.manual", { inputs: [{ name: "env", type: "string" }] }, { name: "Manual" })), false);
    assert.equal(offered(node("a", "agent", {}, { name: "Agent" })), false);
  });

  it("keep the notes already written, clear of the blocks they add", () => {
    const note = node("n", "note", { text: "Ask Ana" }, { position: { x: 0, y: 300 } });
    const next = applyStarter(workflow([manual(), note]), "nightly-agent-task", sequentialIds());
    assert.deepEqual(next.nodes.find((entry) => entry.id === "n"), note);
    const added = next.nodes.filter((entry) => entry.id !== "n");
    assert.ok(added.length > 1);
    assert.ok(added.every((entry) => entry.id !== "t" && entry.position.y >= 460));
  });

  it("leave a configured trigger alone", () => {
    const draft = workflow([node("t", "trigger.schedule", {}, { name: "Schedule" })]);
    assert.equal(applyStarter(draft, "nightly-agent-task", sequentialIds()), draft);
  });
});
