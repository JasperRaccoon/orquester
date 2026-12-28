import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { nodeSummary } from "./catalog-ui.ts";
import { node } from "./testing.ts";

describe("the gate block in the editor", () => {
  it("its line: the question, else its choices; who decides when it is not the user", () => {
    assert.equal(nodeSummary(node("Gate", "gate")), "Approve / Reject");
    assert.equal(nodeSummary(node("Gate", "gate", { question: "  Deploy\n {{ nodes.Build.output.version }}?" })), "Deploy {{ nodes.Build.output.version }}?");
    const agent = node("Gate", "gate", {
      decider: { kind: "agent", prompt: { kind: "text", text: "" }, chain: [{ agent: "claude", model: "default", accounts: { strategy: "least-used" } }], maxMinutes: 60 }
    });
    assert.equal(nodeSummary(agent, { agentLabel: () => "Claude Code" }), "Claude Code decides · Approve / Reject");
    assert.equal(nodeSummary(node("Gate", "gate", { decider: { kind: "launcher", maxMinutes: 60 }, question: "Ship?" })), "The launching chat decides · Ship?");
    assert.equal(nodeSummary(node("Gate", "gate", { choices: [] })), "No choices yet");
  });
});

describe("the wait block in the editor", () => {
  it("its line carries rounded minutes into the hour", () => {
    assert.equal(nodeSummary(node("Wait", "wait", { kind: "duration", minutes: 119.995 })), "Wait 2 h");
  });
});

describe("the manual trigger in the editor", () => {
  it("a manual trigger's line names its typed inputs, else says whether it has an example", () => {
    assert.equal(nodeSummary(node("t", "trigger.manual")), "Run now");
    assert.equal(nodeSummary(node("t", "trigger.manual", { inputExample: "{}" })), "Run now · with input");
    assert.equal(nodeSummary(node("t", "trigger.manual", { inputs: [{ name: "env", type: "string" }] })), "Run now · 1 input: env");
    const four = ["a", "b", "c", "d"].map((name) => ({ name, type: "string" }));
    assert.equal(nodeSummary(node("t", "trigger.manual", { inputs: four, inputExample: "{}" })), "Run now · 4 inputs: a, b, c, …");
  });
});
