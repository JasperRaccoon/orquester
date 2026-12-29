import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import { defaultRuntimeModeFor, findReasoningDescriptor, type ProviderSnapshot, type RuntimeEvent } from "@orquester/api/agent-chat";
import { createFakeContext } from "../codex/testing.ts";
import { adapterFactory } from "../index.ts";
import { AntigravityEvents } from "./events.ts";
import { pendingAntigravitySnapshot } from "./index.ts";
import { recordingSessionTools } from "../../session-tools/testing.ts";
import { systemClock } from "../../orchestration/runtime-seams.ts";
import { buildProviderEnv } from "../../support/env.ts";

// A synthetic ACP v1 subprocess. It has no network access requirements or Google credentials.
const mockCli = `#!/usr/bin/env node
const lines = require("node:readline").createInterface({ input: process.stdin });
const send = frame => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
const sessionId = "google-session";
const update = data => send({ method: "session/update", params: { sessionId, update: data } });
const select = (id, currentValue, values) => ({ id, currentValue, type: "select", options: values.map(value => ({ value, name: value })) });
let model = "first", mode = "default", effort = process.env.AGY_CLI_AUTO_COMPACT_OVERRIDE ?? "low", pending, resumed = false;
const options = () => [
  select("model", model, ["first", "second"]),
  select("thought_level", effort, model === "first" ? ["low"] : ["low", "high"]),
  select("mode", mode, ["default", "accept-edits", "plan"])
];
lines.on("line", line => {
  const { id, method, params, result } = JSON.parse(line);
  const reply = result => send({ id, result });
  if (method === "initialize") {
    if (process.argv[2] !== "acp" || params.clientInfo.name !== "orquester" || process.env.GEMINI_API_KEY ||
        process.argv.includes("--dangerously-skip-permissions")) process.exit(3);
    return reply({ protocolVersion: 1, agentInfo: { name: "Antigravity ACP Server", version: "1.5.30" },
      agentCapabilities: { _meta: { antigravity: { systemPrompt: { append: true } } }, sessionCapabilities: { resume: {}, close: {} }, promptCapabilities: { image: true } } });
  }
  if (method === "authenticate") process.exit(4);
  if (process.env.NO_LOGIN) return send({ id, error: { code: -32000, message: "private token data" } });
  if (method === "session/list") return reply({ sessions: [] });
  if (method === "session/new" || method === "session/resume") {
    resumed = params.sessionId === sessionId;
    if (params.cwd === process.env.HOME) {
      const server = params.mcpServers[0];
      if (server?.name !== "orquester" || !server.headers[0]?.value.startsWith("Bearer ") ||
          !params._meta?.antigravity?.systemPrompt?.append) process.exit(6);
    } else if (params.mcpServers.length) process.exit(7);
    update({ sessionUpdate: "available_commands_update", availableCommands: [{ name: "compact", description: "Summarize" }] });
    return reply(resumed ? {} : { sessionId, configOptions: options() });
  }
  if (method === "session/close") return reply({});
  if (method === "session/set_config_option") {
    if (params.configId === "model") model = params.value;
    if (params.configId === "thought_level") effort = params.value;
    if (params.configId === "mode") mode = params.value;
    return reply({ configOptions: options() });
  }
  if (method === "session/prompt") {
    pending = id;
    if (params.prompt[0]?.text === "question") {
      return send({ id: 101, method: "session/request_permission", params: {
        sessionId, toolCall: { toolCallId: "interaction_123", title: "Which?" },
        options: [{ kind: "allow_once", optionId: "1", name: "One" }, { kind: "allow_once", optionId: "2", name: "Two" }]
      } });
    }
    if (params.prompt[0]?.text === "expired") {
      return send({ id, error: { code: -32000, message: "private token data" } });
    }
    if (process.env.AGY_CLI_AUTO_COMPACT_OVERRIDE) update({ sessionUpdate: "usage_update", used: 5, size: 500000 });
    const image = params.prompt.find(part => part.type === "image");
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: [model, mode, effort, resumed, image?.data].join("/") } });
    update({ sessionUpdate: "tool_call", toolCallId: "cmd", kind: "execute", title: "Test", status: "pending", rawInput: { CommandLine: "git status --short" } });
    send({ id: 100, method: "session/request_permission", params: { sessionId, toolCall: { toolCallId: "cmd", title: "Test", kind: "execute" },
      options: [{ kind: "allow_always", optionId: "persist", name: "Always" }, { kind: "allow_once", optionId: "one", name: "Once" }] } });
    return;
  }
  if (method === "session/cancel") return send({ id: pending, result: { stopReason: "cancelled" } });
  if (id === 101) {
    return send({ id: pending, result: { stopReason: result.outcome.optionId === "2" ? "end_turn" : "refusal" } });
  }
  if (id === 100) {
    if (result.outcome.outcome === "cancelled") return;
    update({ sessionUpdate: "tool_call_update", toolCallId: "cmd", status: "completed", rawOutput: result.outcome.optionId });
    return send({ id: pending, result: { stopReason: result.outcome.optionId === "one" ? "end_turn" : "refusal" } });
  }
  process.exit(5);
});`;

async function setup(t: TestContext, loggedIn = true) {
  const login = { valid: loggedIn, installed: true };
  const cwd = await mkdtemp(join(tmpdir(), "orq-agy-test-"));
  const bin = join(cwd, "agy.cjs");
  await writeFile(bin, mockCli, { mode: 0o700 });
  const tools = recordingSessionTools();
  const adapter = await adapterFactory("antigravity")(createFakeContext({
    sessionTools: tools,
    clock: systemClock,
    resolveBin: async refId => refId === "agy" && login.installed ? bin : null,
    buildEnv: () => buildProviderEnv({
      adapter: "antigravity", sessionPath: process.env.PATH!, tmpDir: cwd, homeDir: cwd,
      extraEnv: { GEMINI_API_KEY: "ambient", NO_LOGIN: login.valid ? undefined : "1" },
      sessionId: "t", launchId: randomUUID()
    }),
    tmpDir: () => cwd,
    resolveAttachmentPath: async () => join(cwd, "image")
  }).context);
  t.after(async () => { await adapter.stopAll(); await rm(cwd, { recursive: true, force: true }); });
  const events = adapter.events[Symbol.asyncIterator]();
  const next = async <K extends RuntimeEvent["type"]>(type: K): Promise<Extract<RuntimeEvent, { type: K }>> => {
    for (;;) {
      const row = await events.next();
      assert.ok(!row.done);
      if (row.value.type === type) return row.value as Extract<RuntimeEvent, { type: K }>;
      if (row.value.type === "session.exited" || row.value.type === "turn.completed") assert.fail(JSON.stringify(row.value));
    }
  };
  const start = { threadId: "t", cwd, home: { kind: "system" as const, path: "" },
    runtimeMode: defaultRuntimeModeFor("agy"), modelSelection: { model: "first" } };
  return { adapter, start, next, tools, login };
}

test("a missing Google login stays in the CLI and does not expose RPC error details", async t => {
  const { adapter, start } = await setup(t, false);
  const status = await adapter.refreshSnapshot();
  assert.equal(status.auth.status, "unauthenticated");
  assert.doesNotMatch(JSON.stringify(status), /private token data/);
  await assert.rejects(adapter.startSession(start), /agy acp .*--login/);
  assert.equal(adapter.hasSession("t"), false);
});

test("ACP catalog, live model and plan, attachments, one-time approval, resume and stop with a pending card", async t => {
  const { adapter, start, next, tools } = await setup(t);
  const background = await adapter.refreshSnapshot({ background: pendingAntigravitySnapshot("2026-01-01T00:00:00Z") });
  assert.equal(background.auth.status, "authenticated");
  assert.equal(background.models[0]?.slug, "default", "automatic checks do not create a discovery session");
  const status = await adapter.refreshSnapshot();
  assert.equal(status.auth.status, "authenticated");
  assert.deepEqual((await adapter.refreshSnapshot({ background: status })).models, status.models);
  assert.equal(tools.grants.length, 0, "discovery gets no access to the chat tools");
  const effort = findReasoningDescriptor(status.models.find(m => m.slug === "second") ?? null);
  assert.deepEqual(effort?.options.map(row => row.id), ["low", "high"]);
  await adapter.startSession(start);
  await writeFile(join(start.cwd, "image"), "abc");
  const turn = await adapter.sendTurn({
    threadId: "t", input: "test", interactionMode: "plan",
    modelSelection: { model: "second", options: [{ id: "thought_level", value: "high" }] },
    attachments: [{ type: "image", name: "a.png", id: "img", mimeType: "image/png", sizeBytes: 3 }]
  });
  assert.equal((await next("content.delta")).payload.delta, "second/plan/high/false/YWJj");
  const approval = await next("request.opened");
  assert.ok(approval.requestId);
  assert.equal(approval.payload.detail, "git status --short");
  assert.equal(approval.payload.dismissible, false);
  await adapter.respondToApproval("t", approval.requestId, "accept");
  assert.equal((await next("item.completed")).payload.status, "completed");
  assert.equal((await next("turn.completed")).payload.stopReason, "end_turn");
  await adapter.stopSession("t");
  assert.ok(tools.grants[0]?.revoked, "stopping revokes the thread's MCP grant");
  await adapter.startSession({ ...start, modelSelection: { model: "second" }, resumeCursor: turn.resumeCursor });
  await adapter.sendTurn({ threadId: "t", input: "again", interactionMode: "default", attachments: [] });
  assert.equal((await next("content.delta")).payload.delta, "second/default/low/true/");
  await next("request.opened");
  await adapter.interruptTurn("t");
  assert.equal((await next("turn.completed")).payload.state, "interrupted");
});

test("a check that fails, finds no binary or finds another version keeps the models and commands", async t => {
  const { adapter, login } = await setup(t);
  const known = await adapter.refreshSnapshot();
  assert.equal(known.models.length, 2);
  assert.equal(known.slashCommands.length, 1);
  const keeps = (snapshot: ProviderSnapshot, status: ProviderSnapshot["status"]) => {
    assert.equal(snapshot.status, status);
    assert.deepEqual([snapshot.models, snapshot.slashCommands], [known.models, known.slashCommands]);
  };
  for (const change of [{ valid: false }, { installed: false }]) {
    for (const explicit of [false, true]) {
      Object.assign(login, change);
      const failed = await adapter.refreshSnapshot(explicit ? undefined : { background: known });
      keeps(failed, "error");
      Object.assign(login, { valid: true, installed: true });
      // What the registry stores after a turn-time auth error.
      keeps(await adapter.refreshSnapshot({ background: { ...failed, auth: { status: "unknown" } } }), "ready");
    }
  }
  const updated = await adapter.refreshSnapshot({ background: { ...known, version: "1.5.29" } });
  assert.equal(updated.version, "1.5.30");
  keeps(updated, "ready");
});

test("the selected model's autocompact limit is the CLI process's, in tokens", async t => {
  const { adapter, start, next } = await setup(t);
  const turn = { threadId: "t", input: "test", interactionMode: "default" as const, attachments: [] };
  await adapter.startSession({ ...start, autoCompactLimits: { first: 300_000, second: 200_000 } });
  await adapter.sendTurn(turn);
  assert.deepEqual((await next("thread.token-usage.updated")).payload.usage, { usedTokens: 5, maxTokens: 500_000, autoCompactAtTokens: 300_000 });
  assert.equal((await next("content.delta")).payload.delta, "first/default/300000/false/");
});

test("a limit over what the model has is said in the chat", async t => {
  const { adapter, start, next } = await setup(t);
  await adapter.startSession({ ...start, autoCompactLimits: { first: 700_000 } });
  await adapter.sendTurn({ threadId: "t", input: "test", interactionMode: "default", attachments: [] });
  assert.match((await next("runtime.warning")).payload.message, /500,000 tokens.*700,000/);
});

test("full access grants only one use and leaves interactions to the user", async t => {
  const { adapter, start, next } = await setup(t);
  await adapter.startSession({ ...start, runtimeMode: "full-access" });
  const input = { threadId: "t", interactionMode: "default" as const, attachments: [] };
  await adapter.sendTurn({ ...input, input: "test" });
  assert.equal((await next("turn.completed")).payload.state, "completed");
  await adapter.sendTurn({ ...input, input: "question" });
  const question = await next("user-input.requested");
  assert.ok(question.requestId);
  await adapter.respondToUserInput("t", question.requestId, { interaction_123: ["2"] });
  assert.equal((await next("turn.completed")).payload.state, "completed");
  await adapter.sendTurn({ ...input, input: "expired" });
  assert.doesNotMatch(JSON.stringify(await next("auth.status")), /private token data/);
  const failure = await next("turn.completed");
  assert.equal(failure.payload.state, "failed");
  assert.doesNotMatch(JSON.stringify(failure), /private token data/);
});

test("a warning about an unknown event never carries the secrets the event holds", () => {
  const rows: RuntimeEvent[] = [];
  const events = new AntigravityEvents(createFakeContext().context, "t", event => rows.push(event));
  const update = { sessionUpdate: "Bearer orq-secret-1", token: "orq-secret-2" };
  events.update(update as unknown as Parameters<AntigravityEvents["update"]>[0]);
  assert.deepEqual(rows.map(event => event.payload), [{ message: "Unrecognized Antigravity update: Bearer [redacted]" }]);
});

test("an odd update costs a warning or its own row, never the turn or the updates after it", () => {
  const rows: RuntimeEvent[] = [];
  const events = new AntigravityEvents(createFakeContext().context, "t", event => rows.push(event));
  events.turnId = "turn-1";
  const update = (value: unknown) => events.update(value as Parameters<AntigravityEvents["update"]>[0]);
  update({ sessionUpdate: "agent_message_chunk" });
  update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: 5 } });
  update({ sessionUpdate: "tool_call", toolCallId: 7, title: "T" });
  update({ sessionUpdate: "tool_call", toolCallId: "1", title: "T", kind: "edit" });
  update({ sessionUpdate: "tool_call_update", toolCallId: "1", title: null, kind: ["x"] });
  update({ sessionUpdate: "session_info_update", title: 3 });
  update({ sessionUpdate: "plan", entries: [null, { content: 5 }] });
  assert.throws(() => update({ sessionUpdate: "plan" }), /Cannot read properties of undefined \(reading 'map'\)/);
  const row = { itemType: "file_change", title: "T", data: {}, status: "inProgress" };
  assert.deepEqual(rows.map(event => [event.type, JSON.parse(JSON.stringify(event.payload))]), [
    ["runtime.warning", { message: "Unsupported Antigravity message content." }],
    ["runtime.warning", { message: "Antigravity sent a tool call without an id." }],
    ["item.started", row],
    ["item.updated", row],
    ["turn.plan.updated", { plan: [{ step: "", status: "pending" }] }]
  ]);
});
