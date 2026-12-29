import assert from "node:assert/strict";
import test from "node:test";
import type { SessionSummary } from "@orquester/api";
import { localServer } from "../server-testing.ts";
import type { CreateAgentChatRequest } from "./service.ts";
import { chatTab } from "./testing.ts";

// workflows: `owner` on `POST /api/sessions`. Route-level, and no host exists: `agentChat.createSession`
// is a fake that records what the route handed it.

const OWNER = { kind: "workflow", workflowId: "wf-1", runId: "run-1", nodeId: "node-1" } as const;

async function harness(t: test.TestContext) {
  const created: CreateAgentChatRequest[] = [];
  const services = {
    sessions: { list: () => [] },
    agentChat: {
      routeDeps: () => undefined,
      protectedPids: () => [],
      createSession: async (req: CreateAgentChatRequest, order: number): Promise<SessionSummary> => {
        created.push(req);
        return chatTab("c1", {
          refId: req.refId,
          projectPath: req.projectPath ?? "",
          cwd: req.cwd ?? "",
          order,
          ...(req.owner ? { owner: req.owner } : {})
        });
      }
    }
  };
  const { app } = await localServer(t, services);
  return { app, created };
}

test("POST /api/sessions hands a valid owner to the chat create and returns it on the summary", async (t) => {
  const h = await harness(t);
  for (const owner of [OWNER, { ...OWNER, workflowId: "w".repeat(200) }]) {
    const res = await h.app.inject({
      method: "POST",
      url: "/api/sessions",
      payload: { kind: "agent-chat", refId: "claude", projectPath: "/w/p", owner: { ...owner, stray: 1 } }
    });
    assert.equal(res.statusCode, 200, res.body);
    assert.deepEqual(res.json().owner, owner);
    assert.deepEqual(h.created.at(-1)!.owner, owner, "only the documented fields reach the service");
  }
  assert.equal(h.created.length, 2);
});

test("POST /api/sessions refuses a malformed owner with 400 INVALID_OWNER before anything is created", async (t) => {
  const h = await harness(t);
  for (const owner of [{ ...OWNER, runId: "" }, { ...OWNER, kind: "cron" }, "wf-1", null]) {
    const res = await h.app.inject({
      method: "POST",
      url: "/api/sessions",
      payload: { kind: "agent-chat", refId: "claude", projectPath: "/w/p", owner }
    });
    assert.equal(res.statusCode, 400, JSON.stringify(owner));
    assert.equal(res.json().code, "INVALID_OWNER");
  }
  assert.equal(h.created.length, 0);
});

test("POST /api/sessions refuses an owner on a terminal tab", async (t) => {
  const h = await harness(t);
  const res = await h.app.inject({
    method: "POST",
    url: "/api/sessions",
    payload: { kind: "shell", refId: "sh", owner: OWNER }
  });
  assert.equal(res.statusCode, 400);
  assert.equal(res.json().code, "INVALID_OWNER");
});

const KNOWLEDGE_OWNER = { kind: "knowledge-indexer", runId: "kr_1" } as const;

test("POST /api/sessions keeps a knowledge-indexer owner on the chat it creates", async (t) => {
  const h = await harness(t);
  const res = await h.app.inject({
    method: "POST",
    url: "/api/sessions",
    payload: { kind: "agent-chat", refId: "claude", projectPath: "/plugin/workers/w1", owner: { ...KNOWLEDGE_OWNER, nodeId: "dropped" } }
  });
  assert.equal(res.statusCode, 200, res.body);
  assert.deepEqual(res.json().owner, KNOWLEDGE_OWNER);
  assert.deepEqual(h.created[0]!.owner, KNOWLEDGE_OWNER);
});
