// End to end, in-process: agent blocks THROUGH THE ENGINE — the runtime as `startDaemon` wires it
// (daemon-wiring.ts: the agent executor, the account preview, the cooldowns in workflow-state.json)
// on real stores in a temp appdir, driven over the real routes, with the `FakeChatHost` standing in
// for the daemon's chat routes (the engine's `DaemonApi`) and a fake clock for everything the agent
// block times.
//
//   - a restart while the agent works: the new runtime re-enters the watcher from run.json and never
//     sends the turn twice (the command id was persisted before the POST).

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { GetWorkflowRunResponse, RunWorkflowResponse, WorkflowRun, WorkflowWriteResponse } from "@orquester/api";
import { join } from "node:path";
import { workflowRunsDir } from "@orquester/config";

import type { AgentBlockOutput } from "./agent/executor.ts";
import { account } from "./agent/testing/fake-context.ts";
import { FakeChatHost } from "./agent/testing/fake-chat-host.ts";
import { FakeClock } from "./agent/testing/fake-clock.ts";
import { Chats, driveUntil, finishedIn, waitForFileState, type Booted } from "./testing/daemon-harness.ts";

const FIXED = { strategy: "fixed", includeSystem: false, soonestResetWindow: "weekly", leastUsedMetric: "max", unknownUsage: "last" } as const;
const ACCOUNTS = [account("claude", "a1", "alpha")];

async function json<T>(h: Booted, method: "GET" | "POST", url: string, payload?: unknown): Promise<{ status: number; body: T }> {
  const res = await h.inject({ method, url, ...(payload !== undefined ? { payload: payload as Record<string, unknown> } : {}) });
  return { status: res.statusCode, body: JSON.parse(res.body) as T };
}

function agentConfig(chain: unknown[], text: string): Record<string, unknown> {
  return { prompt: { kind: "text", text }, chain, autonomyNote: true };
}

describe("e2e: agent blocks through the engine", () => {
  test("a restart while the agent works resumes the watcher and never sends the turn twice", async (t) => {
    const clock = new FakeClock("2026-09-28T12:00:00.000Z");
    const host = new FakeChatHost({
      clock,
      accounts: ACCOUNTS,
      behaviour: () => [{ kind: "say", text: "working on it" }, { kind: "wait", ms: 10 * 60_000 }, { kind: "say", text: "all done" }]
    });
    const chats = await Chats.create(host, clock, t);
    let h = await chats.boot();
    try {
      const created = await json<WorkflowWriteResponse>(h, "POST", "/api/workflows", {
        name: "Long agent",
        project: { kind: "existing", projectPath: chats.projectPath },
        nodes: [
          { id: "start", type: "trigger.manual", name: "Start" },
          { id: "work", type: "agent", name: "Work", config: { ...agentConfig([{ agent: "claude", model: "opus", accounts: { ...FIXED, accounts: ["a1"] } }], "Run {{ workflow.name }} ({{ workflow.id }})."), session: { kind: "new", title: "{{ workflow.name }} · chat" } } }
        ],
        edges: [{ source: "Start", target: "Work" }]
      });
      const workflowId = created.body.workflow.id;
      const runId = (await json<RunWorkflowResponse>(h, "POST", `/api/workflows/${workflowId}/run`, {})).body.runId!;

      // Until the turn is running at the provider and the block's WaitingOn says so on disk.
      await driveUntil(h, clock, () => host.turnLog.length === 1 && host.session(host.sessionsOwnedBy("work")[0]!.id).activeTurnId !== null, "the turn to start");
      const persisted = await waitForFileState(join(workflowRunsDir(chats.dir.root), runId, "run.json"), () => h.runStore.load(runId), (run) => (run?.blocks.work?.waitingOn as { phase?: string } | undefined)?.phase === "watching");
      const waitingOn = persisted!.blocks.work!.waitingOn as { kind: string; commandId: string; phase: string };
      assert.equal(waitingOn.kind, "agent");
      assert.equal(waitingOn.phase, "watching", JSON.stringify(waitingOn));

      await h.close();
      h = await chats.boot();
      await driveUntil(h, clock, finishedIn(h, runId), "the resumed run");
      const run = (await json<GetWorkflowRunResponse>(h, "GET", `/api/workflow-runs/${runId}`)).body.run as WorkflowRun;
      assert.equal(run.status, "succeeded", JSON.stringify(run.blocks.work, null, 2));
      assert.equal((run.blocks.work!.output as AgentBlockOutput).text, "working on it\n\nall done", "the turn's whole answer");
      assert.equal(run.blocks.work!.attempt, 1, "resumed, not retried");
      assert.equal(host.commandCount("turn"), 1, "the turn was sent once");
      assert.deepEqual(run.blocks.work!.warnings ?? [], [], "workflow expressions resolve without missing-data warnings");
      assert.ok(host.turnLog[0]!.input.startsWith(`Run Long agent (${workflowId}).`), host.turnLog[0]!.input);
      assert.equal(host.sessionsOwnedBy("work")[0]!.title, "Long agent · chat");
      assert.equal(host.sessionsOwnedBy("work").length, 1, "one session");
    } finally {
      await h.close();
    }
  });
});
