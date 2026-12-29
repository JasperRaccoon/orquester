/** The gate host on its own; `engine-gates.test.ts` runs gates through the engine. */

import assert from "node:assert/strict";
import { test } from "node:test";

import type { WorkflowGateState } from "@orquester/api";

import type { PersistedRun } from "../contracts.ts";
import { ManualClock, sequentialIds, silentLogger, workflow } from "../testing/fakes.ts";
import { createGateHost, type GateRunAccess } from "./host.ts";

test("a gate cancelled while its decision is being written is cancelled when that write fails, never waiting again", async () => {
  const gate = {
    gateId: "a",
    runId: "r",
    nodeId: "g",
    question: "Go?",
    choices: [{ id: "yes", label: "Yes", comment: "optional" }],
    decider: { kind: "human", label: "you" },
    phase: "person"
  } as WorkflowGateState;
  const run = { id: "r", blocks: {}, gates: { a: gate } } as unknown as PersistedRun;
  let answer!: (failed: string | null) => void;
  const access: GateRunAccess = {
    run,
    workflow: workflow("w", []),
    alive: () => true,
    redact: (value) => value,
    save: () => new Promise((resolve) => (answer = resolve)),
    touched: () => undefined,
    parent: () => null,
    children: () => []
  };
  const host = createGateHost({
    clock: new ManualClock(),
    mintId: sequentialIds(),
    logger: silentLogger(),
    access: () => access,
    activeRuns: () => [access],
    loadRun: async () => null,
    retainedRuns: async () => [],
    notifier: () => undefined,
    stopped: () => false
  });

  const decided = assert.rejects(host.decideRequest("r", "a", { choice: "yes" }, { kind: "user" }), { statusCode: 503, code: "WORKFLOWS_UNAVAILABLE" });
  host.cancel("r", "a");
  answer("ENOSPC");
  await decided;
  const after = run.gates!.a!;
  assert.deepEqual([after.decision, after.cancelled, run.pendingGates], [undefined, true, undefined]);
});
