/**
 * The conversation family through THE executor with the approval-port double, for
 * chat and external callers: reply modes (wait / notify / none) over the
 * reply-subscription routes, provenance header v2, the exchange (`causedBy`, hop
 * cap), queue-not-steer for external waits, the release of a cancelled wait,
 * `create_session`'s defaults, caps, lineage (`opened` / `delegate`, `agentCreated`)
 * and account source, forks marked `agentCreated`, merge-back for forks only, and
 * `wait_for_session`'s settle wait (content rights, empty replies, `WAIT_CYCLE`).
 */

import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { boxPathMapFor, hostToBoxPath, type SessionSummary } from "@orquester/api";
import { agentChatRoutes, parseThreadMessage, THREAD_MESSAGE_CONTEXT_KIND, UNTRUSTED_NOTICE, type ThreadSnapshotPayload } from "@orquester/api/agent-chat";

import { registerWait, waitsOn } from "../../agent-chat/waits.ts";
import { FakeApprovalPort, testCaller } from "../catalog/approval-double.ts";
import type { ThreadCaller } from "../catalog/contract.ts";
import { toolByName } from "../catalog/index.ts";
import { chatToolByName } from "../../session-tools/legacy-aliases.ts";
import { executeToolCall } from "../executor.ts";
import { chatSummary, head, message, snapshot, stamp, turn } from "../fixtures.ts";
import { busEvent, FakeDaemonApi } from "../testing.ts";

const ROOT = realpathSync(mkdtempSync(join(tmpdir(), "umcp-t8-")));
const WS = join(ROOT, "w");
const OWN = join(WS, "jaspersito/orquester");
const SAME = join(WS, "jaspersito/orquester-3");
const OTHER = join(WS, "beta/app");
for (const dir of [OWN, SAME, OTHER, join(OWN, "src")]) mkdirSync(dir, { recursive: true });
/** Outside the sandbox (`fsRoot` is ROOT). */
const OUTSIDE = realpathSync(mkdtempSync(join(tmpdir(), "umcp-t8-outside-")));
symlinkSync(OUTSIDE, join(OWN, "escape"));
symlinkSync(OTHER, join(OWN, "sidestep"));
/** A project directory that is itself a link out of the sandbox. */
symlinkSync(OUTSIDE, join(WS, "jaspersito/linked"));
test.after(() => { rmSync(ROOT, { recursive: true, force: true }); rmSync(OUTSIDE, { recursive: true, force: true }); });

const tab = (id: string, projectPath: string, over: Partial<SessionSummary> = {}) => chatSummary({ id, title: `Chat ${id}`, projectPath, cwd: projectPath, ...over });

function tabs(): SessionSummary[] {
  return [
    tab("me", OWN, { title: "Implement auth", accountId: "acc-1" }),
    tab("peer", OWN, { title: "Peer", refId: "codex" }),
    tab("near", SAME, { title: "Near" }),
    tab("far", OTHER, { title: "Far" }),
    tab("fork", OWN, { title: "My fork", lineage: { parentThreadId: "me", relation: "fork", createdAt: stamp(1), agentCreated: true } }),
    tab("task", OWN, { title: "My task", lineage: { parentThreadId: "me", relation: "delegate", createdAt: stamp(1), agentCreated: true } })
  ];
}

const registry = { shells: [], ides: [], fileExplorers: [], browsers: [], agents: [
  { id: "claude", kind: "agent", name: "Claude Code", bin: ["claude"], enabled: true, installState: "idle", chat: { adapter: "claude" } },
  { id: "codex", kind: "agent", name: "Codex", bin: ["codex"], enabled: true, installState: "idle", chat: { adapter: "codex" } }
] };
const effort = { optionDescriptors: [{ id: "effort", label: "Effort", type: "select", options: [{ id: "medium", label: "Medium", isDefault: true }, { id: "high", label: "High" }] }] };
const providers = { hostInstanceId: "h", providers: [
  { id: "claude", refIds: ["claude"], installed: true, version: "2", status: "ready", auth: { status: "authenticated" }, checkedAt: stamp(0), slashCommands: [], skills: [], capabilities: { showPlanModeToggle: true },
    models: [{ slug: "claude-fable-5-1[1m]", name: "Fable", isDefault: true, capabilities: effort }, { slug: "claude-3", name: "Old", isLegacy: true, capabilities: null }] },
  { id: "codex", refIds: ["codex"], installed: true, version: "1", status: "ready", auth: { status: "authenticated" }, checkedAt: stamp(0), slashCommands: [], skills: [], capabilities: { showPlanModeToggle: false },
    models: [{ slug: "gpt-old", name: "Old", isDefault: true, isLegacy: true, capabilities: null }, { slug: "gpt-5", name: "GPT-5", capabilities: effort }] }
] };
const accounts = { accounts: [{ id: "acc-1", agent: "claude", label: "work", email: "me@example.com", plan: null, needsReauth: false, createdAt: stamp(0), importedAt: stamp(0) }], defaults: { claude: null, codex: null, grok: null } };

function thread(id: string, over: Partial<ThreadSnapshotPayload> = {}): ThreadSnapshotPayload {
  return snapshot({ head: head({ id, runtimeMode: "auto" }), items: [message("user", `ask ${id}`), message("assistant", `reply of ${id}`)], turns: [turn()], ...over });
}

interface RigOptions {
  sessions?: SessionSummary[];
  threads?: Record<string, ThreadSnapshotPayload>;
  /** The executor's clock (default: the real one). */
  now?: () => number;
}

function rig(options: RigOptions = {}) {
  const api = new FakeDaemonApi();
  api.fsRoot = ROOT;
  api.workspacesDir = WS;
  const sessions = options.sessions ?? tabs();
  const threads: Record<string, ThreadSnapshotPayload> = { me: thread("me", { head: head({ id: "me", runtimeMode: "full-access" }) }), ...options.threads };
  api.on("GET", "/api/sessions", ({ query }) => ({ status: 200, body: query?.projectPath ? sessions.filter((s) => s.projectPath === query.projectPath) : sessions }))
    .on("GET", "/api/registry", { status: 200, body: registry })
    .on("GET", "/api/agent/providers", { status: 200, body: providers })
    .on("GET", "/api/agent-accounts", { status: 200, body: accounts })
    .on("GET", "/api/workspaces", { status: 200, body: [] })
    .on("GET", "/api/accounts", { status: 200, body: [] });
  for (const s of sessions) api.on("GET", agentChatRoutes.thread(s.id), () => ({ status: 200, body: { kind: "snapshot", thread: threads[s.id] ?? thread(s.id) } }));
  const port = new FakeApprovalPort({ outcome: "approved", approvalId: "" });
  const caller = (over: Partial<ThreadCaller> = {}): ThreadCaller =>
    testCaller({ title: "Implement auth", projectPath: OWN, workspace: "jaspersito", cwd: OWN, callId: `call-${Math.random()}`, runtimeMode: "full-access", ...over });
  const deps = { approvals: port, lookup: (n: string, audience: "external" | "chat") => toolByName(n, audience), newId: () => "ex-new", ...(options.now ? { now: options.now } : {}) };
  const call = (name: string, args: Record<string, unknown>, over: Partial<ThreadCaller> = {}, signal = new AbortController().signal) =>
    executeToolCall(deps, { name, arguments: args }, { caller: caller(over), api, signal });
  const external = (name: string, args: Record<string, unknown>, signal = new AbortController().signal) =>
    executeToolCall(deps, { name, arguments: args }, { caller: { kind: "external" }, api, signal });
  return { api, port, call, external, sessions, threads };
}

const body = (result: CallToolResult) => result.structuredContent as Record<string, any>;
const code = (result: CallToolResult) => (result.isError ? body(result).code : undefined);
const posted = (api: FakeDaemonApi, path: string) => api.calls.filter((c) => c.method === "POST" && c.path === path).map((c) => c.body as Record<string, any>);

/** The reply-subscription routes as the router answers them. */
function replyRoutes(api: FakeDaemonApi, target: string, wait: (body: any) => any = () => ({ outcome: "replied", turnId: "t9", state: "completed", reply: "Found 3 issues." })) {
  api.on("POST", agentChatRoutes.replySubscriptions(target), { status: 200, body: { subscriptionId: "sub-1", commandId: "cmd-1", delivery: "sent", seq: 4 } });
  api.on("POST", agentChatRoutes.replySubscriptionWait(target, "sub-1"), ({ body: b }) => ({ status: 200, body: wait(b) }));
}

// ---------------------------------------------------------------------------
// send_message
// ---------------------------------------------------------------------------

test("send_message notify: persisted subscription with a v2 header, the new exchange at hop 1, the chip; returns at once", async () => {
  const r = rig();
  replyRoutes(r.api, "peer");
  const result = await r.call("send_message", { sessionId: "peer", text: "Review my diff", reply: "notify" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [sub] = posted(r.api, agentChatRoutes.replySubscriptions("peer"));
  assert.equal(sub.fromThreadId, "me");
  assert.equal(sub.reply, "notify");
  assert.equal(sub.origin, "sent");
  assert.deepEqual(sub.causedBy, { threadId: "me", exchangeId: "ex-new", hop: 1 });
  assert.deepEqual(sub.context.map((c: { kind: string }) => c.kind), [THREAD_MESSAGE_CONTEXT_KIND]);
  assert.match(sub.idempotencyKey, /^[0-9a-f]{64}$/);
  const parsed = parseThreadMessage(sub.input)!;
  assert.equal(parsed.origin, "sent");
  assert.equal(parsed.fromSessionId, "me");
  assert.equal(parsed.fromProject, "jaspersito/orquester");
  assert.equal(parsed.body, "Review my diff");
  assert.match(sub.input, /goes back to it automatically/);
  assert.equal(body(result).willNotify, true);
  assert.equal(body(result).delivery, "sent");
  assert.deepEqual(body(result).threadRef, { threadId: "peer", title: "Peer", relation: "thread" });
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptionWait("peer", "sub-1")).length, 0, "notify never waits");
});

test("send_message wait: the bound turn's reply, marked as another agent's words; a running exchange continues at hop + 1", async () => {
  const r = rig();
  replyRoutes(r.api, "peer");
  const result = await r.call("send_message", { sessionId: "peer", text: "Re-review", timeoutSeconds: 30 }, { exchange: { id: "ex-1", hop: 2 } });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.deepEqual(posted(r.api, agentChatRoutes.replySubscriptions("peer"))[0]!.causedBy, { threadId: "me", exchangeId: "ex-1", hop: 3 });
  assert.deepEqual(posted(r.api, agentChatRoutes.replySubscriptionWait("peer", "sub-1"))[0], { timeoutSeconds: 30 });
  const out = body(result);
  assert.equal(Object.keys(out)[0], "notice");
  assert.equal(out.notice, UNTRUSTED_NOTICE);
  assert.equal(out.outcome, "completed");
  assert.equal(out.reply, "Found 3 issues.");
  assert.equal(out.turnId, "t9");
});

test("send_message wait: a question or the timeout goes on as notify; an empty reply says so; a closed target too", async () => {
  const cases: [unknown, Record<string, unknown>][] = [
    [{ outcome: "notify", reason: "needs-input", willNotify: true }, { outcome: "needs-input", willNotify: true }],
    [{ outcome: "notify", reason: "timeout", willNotify: true }, { outcome: "timeout", willNotify: true }],
    [{ outcome: "replied", turnId: "t9", state: "completed", emptyReply: true }, { outcome: "completed", emptyReply: true, hint: true }],
    [{ outcome: "replied", turnId: "t9", state: "failed", error: "boom" }, { outcome: "failed", error: "boom" }],
    [{ outcome: "closed" }, { outcome: "closed" }]
  ];
  for (const [answer, expected] of cases) {
    const r = rig();
    replyRoutes(r.api, "peer", () => answer);
    const out = body(await r.call("send_message", { sessionId: "peer", text: "?" }));
    for (const [key, value] of Object.entries(expected)) {
      if (key === "hint") assert.equal(typeof out.hint, "string");
      else assert.deepEqual(out[key], value, `${JSON.stringify(answer)}: ${key}`);
    }
  }
});

test("send_message wait cancelled: the waiter is released through its route, once, so the reply comes as a message", async () => {
  const r = rig();
  r.api.on("POST", agentChatRoutes.replySubscriptions("peer"), { status: 200, body: { subscriptionId: "sub-1", commandId: "cmd-1", delivery: "queued", queueEntryId: "cmd-1" } });
  let answer!: (value: unknown) => void;
  const waited = new Promise((resolve) => { answer = resolve; });
  let arrived!: () => void;
  const waiting = new Promise<void>((resolve) => { arrived = resolve; });
  // The wait answers only once released.
  const realRequest = r.api.request.bind(r.api);
  r.api.request = async (method, path, opts) => {
    if (path === agentChatRoutes.replySubscriptionWait("peer", "sub-1")) {
      r.api.calls.push({ method, path, body: opts?.body });
      arrived();
      return (await waited) as never;
    }
    return realRequest(method, path, opts);
  };
  let releases = 0;
  r.api.on("POST", agentChatRoutes.replySubscriptionRelease("peer", "sub-1"), () => {
    releases += 1;
    answer({ status: 200, body: { outcome: "notify", reason: "timeout", willNotify: true } });
    return { status: 200, body: { released: true, state: "notify" } };
  });
  const controller = new AbortController();
  const running = r.call("send_message", { sessionId: "peer", text: "Long job" }, {}, controller.signal);
  await waiting;
  controller.abort();
  const result = await running;
  assert.equal(releases, 1, "one release: the router's tombstone makes it deterministic in every order");
  assert.equal(body(result).willNotify, true);
});

test("send_message none: a working target is steered with a header asking for a send_message answer; one waiting for its user is refused", async () => {
  const working = thread("peer", { head: head({ id: "peer", runtimeMode: "auto", session: { status: "running", activeTurnId: "t2" } }) });
  const r = rig({ threads: { peer: working } });
  r.api.on("POST", "/api/sessions/peer/turn", { status: 200, body: { seq: 12 } });
  const result = await r.call("send_message", { sessionId: "peer", text: "FYI: tests are green", reply: "none" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [turnBody] = posted(r.api, "/api/sessions/peer/turn");
  // `peer` runs auto, narrower than this Full access chat: it may not message back, and is told so.
  assert.match(turnBody!.input, /The sender can't be messaged from this chat; your answer is visible in this chat\./);
  assert.doesNotMatch(turnBody!.input, /send_message/);
  assert.deepEqual(turnBody!.causedBy, { threadId: "me", exchangeId: "ex-new", hop: 1 });
  assert.equal(turnBody!.ifIdle, undefined, "none steers");
  const peerOfSameMode = rig({ threads: { peer: working } });
  peerOfSameMode.api.on("POST", "/api/sessions/peer/turn", { status: 200, body: { seq: 13 } });
  await peerOfSameMode.call("send_message", { sessionId: "peer", text: "FYI", reply: "none" }, { runtimeMode: "auto" });
  assert.match(posted(peerOfSameMode.api, "/api/sessions/peer/turn")[0]!.input, /To answer, call send_message with sessionId me\./, "a receiver as broad as the sender may answer");
  assert.equal(body(result).outcome, "sent");
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptions("peer")).length, 0);

  const asking = thread("peer", { pending: { approvals: [{ requestId: "r1", requestKind: "command", createdAt: stamp(5) }], userInputs: [] } as never });
  const refused = rig({ threads: { peer: asking } });
  const out = await refused.call("send_message", { sessionId: "peer", text: "hi", reply: "none" });
  assert.equal(code(out), "PENDING_REQUEST");
  assert.match(body(out).message, /reply "wait" or "notify"/);
  assert.doesNotMatch(body(out).message, /answer_question|resolve_approval|dismiss_question/);
});

test("send_message refusals: self, the exchange cap (before any route), a broader target, implementPlan while planning or with a text", async () => {
  const r = rig();
  replyRoutes(r.api, "peer");
  assert.equal(code(await r.call("send_message", { sessionId: "me", text: "hi" })), "PERMISSION_DENIED");
  const capped = await r.call("send_message", { sessionId: "peer", text: "hi" }, { exchange: { id: "ex-1", hop: 8 } });
  assert.equal(code(capped), "EXCHANGE_LIMIT");
  assert.match(body(capped).message, /Summarise for your user/);
  assert.equal(r.api.calls.filter((c) => c.method === "POST").length, 0, "nothing posted past the cap");
  const atSeven = await r.call("send_message", { sessionId: "peer", text: "hi", reply: "notify" }, { exchange: { id: "ex-1", hop: 7 } });
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptions("peer"))[0]!.causedBy.hop, 8, "hop 8 is the last allowed");
  assert.equal(atSeven.isError, undefined);
  const broader = rig({ threads: { peer: thread("peer", { head: head({ id: "peer", runtimeMode: "full-access" }) }) } });
  assert.equal(code(await broader.call("send_message", { sessionId: "peer", text: "hi" }, { runtimeMode: "auto" })), "PERMISSION_DENIED");
  const planning = await r.call("send_message", { sessionId: "peer", implementPlan: true }, { planning: true });
  assert.equal(code(planning), "PERMISSION_DENIED");
  assert.match(body(planning).message, /planning/);
  assert.equal(code(await r.call("send_message", { sessionId: "peer", implementPlan: true, text: "and this" })), "INVALID_ARGUMENT", "the plan is the whole message");
});

test("send_message carries plan mode on, and refuses an agent with no plan mode while planning", async () => {
  const r = rig();
  replyRoutes(r.api, "near");
  const planned = await r.call("send_message", { sessionId: "near", text: "Plan the migration", reply: "notify" }, { planning: true });
  assert.equal(planned.isError, undefined, JSON.stringify(body(planned)));
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptions("near"))[0]!.interactionMode, "plan");
  assert.equal(body(planned).planMode, true);
  // `peer` runs Codex, whose capabilities show no plan mode.
  const refused = await r.call("send_message", { sessionId: "peer", text: "Plan it" }, { planning: true });
  assert.equal(code(refused), "PERMISSION_DENIED");
});

test("send_message implementPlan: the plan as the GUI's Implement sends it (no header: the host marks it implemented), chip and exchange kept", async () => {
  const plan = { kind: "activity", id: "plan-1", tone: "info", activityKind: "turn.proposed.completed", summary: "Plan", payload: { planMarkdown: "1. Do it" }, turnId: "t1", createdAt: stamp(3), updatedAt: stamp(3) };
  const r = rig({ threads: { peer: thread("peer", { items: [message("user", "plan please"), plan as never] }) } });
  r.api.on("POST", "/api/sessions/peer/turn", { status: 200, body: { seq: 3 } });
  const result = await r.call("send_message", { sessionId: "peer", implementPlan: true, reply: "none" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [turnBody] = posted(r.api, "/api/sessions/peer/turn");
  assert.equal(turnBody!.input, "PLEASE IMPLEMENT THIS PLAN:\n1. Do it");
  assert.equal(turnBody!.interactionMode, "default");
  assert.deepEqual(turnBody!.context.map((c: { kind: string }) => c.kind), [THREAD_MESSAGE_CONTEXT_KIND]);
  assert.equal(turnBody!.causedBy.hop, 1);
});

test("send_message from a chat in a Windows box: its C:\\orq\\… and backslash attachment paths upload the host files", async () => {
  const r = rig();
  replyRoutes(r.api, "peer");
  writeFileSync(join(OWN, "src", "shot.png"), "png-bytes");
  const boxPaths = boxPathMapFor("win32");
  const boxed = hostToBoxPath(boxPaths, join(OWN, "src", "shot.png"));
  const attachments = [{ path: boxed }, { path: `c:${boxed.slice(2).replace(/\\/g, "/")}` }, { path: "w\\jaspersito\\orquester\\src\\shot.png" }];
  const sent = await r.call("send_message", { sessionId: "peer", text: "see", reply: "notify", attachments }, { boxPaths });
  assert.equal(sent.isError, undefined, JSON.stringify(body(sent)));
  assert.deepEqual(r.api.uploads.map((u) => [u.meta.name, u.bytes.toString("utf8")]), Array.from({ length: 3 }, () => ["shot.png", "png-bytes"]));
});

test("send_message across projects: Full access acts in its workspace; a supervised caller gets a composed boundary card, never raw arguments", async () => {
  const r = rig();
  replyRoutes(r.api, "near");
  assert.equal((await r.call("send_message", { sessionId: "near", text: "hi", reply: "notify" })).isError, undefined);
  assert.equal(r.port.cards.length, 0);
  const supervised = rig({ threads: { near: thread("near", { head: head({ id: "near", runtimeMode: "approval-required" }) }) } });
  replyRoutes(supervised.api, "near");
  const attached = await supervised.call("send_message", { sessionId: "near", text: "Please look", reply: "notify", attachments: [{ name: "a.png", base64: Buffer.from("png-bytes").toString("base64") }] }, { runtimeMode: "approval-required" });
  assert.equal(attached.isError, undefined, JSON.stringify(body(attached)));
  const [card] = supervised.port.cards;
  assert.equal(card!.kind, "boundary");
  assert.equal(card!.family, "cross-project");
  const shown = JSON.stringify(card!.sections);
  assert.match(shown, /Please look/);
  assert.match(shown, /a\.png \(\d+ bytes\)/);
  assert.doesNotMatch(shown, new RegExp(Buffer.from("png-bytes").toString("base64")), "no attachment bytes on the card");
  // A workflow-owned chat never acts in another project.
  const owned = await r.call("send_message", { sessionId: "near", text: "hi", reply: "notify" }, { workflowOwned: true });
  assert.equal(code(owned), "PERMISSION_DENIED");
});

test("an old host's thread_send {wait} (the real alias onto send_message): no subscription — the old steer-and-wait, a registered wait (WAIT_CYCLE)", async () => {
  const r = rig();
  const release = registerWait("peer", "me");
  try {
    // The production alias lookup: thread_send {wait: true} → send_message {reply: "wait"} with ctx.legacyAlias "thread_send".
    const deps = { approvals: r.port, lookup: (name: string) => chatToolByName(name) };
    const cycle = await executeToolCall(deps, { name: "thread_send", arguments: { threadId: "peer", text: "hi", wait: true } }, {
      caller: testCaller({ title: "Implement auth", projectPath: OWN, workspace: "jaspersito", cwd: OWN, runtimeMode: "full-access" }),
      api: r.api, signal: new AbortController().signal
    });
    assert.equal(code(cycle), "WAIT_CYCLE");
  } finally {
    release();
  }
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptions("peer")).length, 0);
});

test("send_message from an external client: notify and delegate are chat-only; wait queues behind a working session under one command id", async () => {
  const r = rig();
  assert.equal(code(await r.external("send_message", { sessionId: "peer", text: "hi", reply: "notify" })), "INVALID_ARGUMENT");
  assert.equal(code(await r.external("create_session", { project: "jaspersito/orquester", agent: "claude", delegate: true })), "INVALID_ARGUMENT");
  let busy = true;
  const posts: Record<string, any>[] = [];
  const done = snapshot({ head: head({ id: "peer" }), turns: [turn(), turn({ turnId: "t2", turnCount: 2, requestedAt: stamp(5), startedAt: stamp(5), completedAt: stamp(6) })], items: [message("assistant", "the new answer", { turnId: "t2" })] });
  r.api.on("GET", agentChatRoutes.thread("peer"), () => ({ status: 200, body: { kind: "snapshot", thread: busy ? thread("peer", { head: head({ id: "peer", session: { status: "running", activeTurnId: "t1" } }), turns: [turn({ state: "running", completedAt: null })] }) : posts.length > 1 ? done : thread("peer") } }));
  const waiters: [number, () => void][] = [];
  const postCount = (n: number) => new Promise<void>((resolve) => { if (posts.length >= n) resolve(); else waiters.push([n, resolve]); });
  r.api.on("POST", "/api/sessions/peer/turn", ({ body: b }) => {
    posts.push(b as Record<string, any>);
    for (const [n, wake] of waiters) if (posts.length >= n) wake();
    return busy ? { status: 409, body: { error: { code: "TURN_NOT_IDLE", message: "working" } } } : { status: 200, body: { seq: 20 } };
  });
  const watching = nextSubscription(r.api);
  const running = r.external("send_message", { sessionId: "peer", text: "Next task", timeoutSeconds: 30 });
  await postCount(1);
  await watching;
  assert.equal(posts[0]!.ifIdle, true, "never a steer");
  busy = false;
  const summaries = r.sessions.map((s) => (s.id === "peer" ? { ...s, latestTurn: { turnId: "t1", state: "completed" as const, startedAt: stamp(0), completedAt: stamp(1) } } : s));
  r.api.on("GET", "/api/sessions", { status: 200, body: summaries });
  const completing = nextSubscription(r.api);
  r.api.emit(busEvent("session.updated", summaries.find((s) => s.id === "peer")));
  await postCount(2);
  await completing;
  assert.equal(posts[1]!.commandId, posts[0]!.commandId, "posted again under the same command id");
  const later = summaries.map((s) => (s.id === "peer" ? { ...s, latestTurn: { turnId: "t2", state: "completed" as const, startedAt: stamp(5), completedAt: stamp(6) } } : s));
  r.api.on("GET", "/api/sessions", { status: 200, body: later });
  r.api.emit(busEvent("session.updated", later.find((s) => s.id === "peer")));
  const result = await running;
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.equal(body(result).outcome, "completed");
  assert.equal(body(result).reply, "the new answer");
});

// ---------------------------------------------------------------------------
// create_session
// ---------------------------------------------------------------------------

function createRoutes(api: FakeDaemonApi, sessions: SessionSummary[]) {
  const creates: Record<string, any>[] = [];
  api.on("POST", "/api/sessions", ({ body: b }) => {
    const req = b as Record<string, any>;
    creates.push(req);
    const created = tab("new", req.projectPath, { title: req.title, refId: req.refId, ...(req.accountId && req.accountId !== "system" ? { accountId: req.accountId } : {}), ...(req.chat?.lineage ? { lineage: { ...req.chat.lineage, createdAt: stamp(9) } } : {}) });
    sessions.push(created);
    return { status: 200, body: created };
  });
  api.on("POST", "/api/sessions/new/turn", { status: 200, body: { seq: 2 } });
  api.on("GET", agentChatRoutes.thread("new"), { status: 200, body: { kind: "snapshot", thread: snapshot({ head: head({ id: "new" }), turns: [] }) } });
  return creates;
}

test("create_session from a chat: an opened child of this chat with its mode, model, options and account; the first turn names its sender", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  const result = await r.call("create_session", { prompt: "Summarise the README" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [req] = creates;
  assert.equal(req!.projectPath, OWN);
  assert.equal(req!.cwd, OWN);
  assert.equal(req!.refId, "claude");
  assert.equal(req!.chat.runtimeMode, "full-access");
  assert.deepEqual(req!.chat.modelSelection, { model: "claude-fable-5-1[1m]", options: [{ id: "effort", value: "high" }] });
  assert.equal(req!.chat.accountId, "acc-1");
  assert.deepEqual(req!.chat.lineage, { parentThreadId: "me", relation: "opened", agentCreated: true });
  const out = body(result);
  assert.equal(out.accountSource, "inherited");
  assert.equal(out.relation, "opened");
  assert.deepEqual(out.threadRef, { threadId: "new", title: "Claude Code", relation: "opened" });
  assert.equal(out.outcome, "sent");
  const [first] = posted(r.api, "/api/sessions/new/turn");
  assert.equal(parseThreadMessage(first!.input)!.origin, "opened");
  assert.match(first!.input, /To answer, call send_message with sessionId me\./, "reply none: the opened chat answers by send_message");
  assert.deepEqual(first!.causedBy, { threadId: "me", exchangeId: "ex-new", hop: 1 });
  assert.ok(JSON.stringify(out).indexOf("me@example.com") === -1, "no account email in a chat result");
});

test("create_session delegate: notify by default, a \"Task:\" title, origin delegated; another agent gets its own defaults (never a legacy model)", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  replyRoutes(r.api, "new");
  const result = await r.call("create_session", { agent: "codex", runtimeMode: "approval-required", prompt: "Review the uncommitted diff\nin this project", delegate: true });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [req] = creates;
  assert.equal(req!.title, "Task: Review the uncommitted diff");
  assert.equal(req!.chat.runtimeMode, "approval-required");
  assert.equal(req!.chat.modelSelection.model, "gpt-5", "the default skips the legacy-flagged model");
  assert.equal(req!.chat.accountId, undefined);
  assert.deepEqual(req!.chat.lineage, { parentThreadId: "me", relation: "delegate", agentCreated: true });
  const [sub] = posted(r.api, agentChatRoutes.replySubscriptions("new"));
  assert.equal(sub!.reply, "notify");
  assert.equal(sub!.origin, "delegated");
  assert.match(sub!.input, /your final reply is its result and goes back automatically/);
  const out = body(result);
  assert.equal(out.accountSource, "family-default");
  assert.equal(out.willNotify, true);
  assert.equal(out.relation, "delegate");
  // A legacy model named explicitly is accepted and marked.
  const legacy = await r.call("create_session", { agent: "codex", model: "gpt-old", prompt: "hi" });
  assert.equal(body(legacy).isLegacy, true);
});

test("create_session delegate: a long title is cut between characters, never inside one", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  replyRoutes(r.api, "new");
  await r.call("create_session", { prompt: "😀".repeat(40), delegate: true });
  assert.equal(creates[0]!.title, `Task: ${"😀".repeat(29)}…`);
});

test("create_session caps and refusals: a broader mode, no prompt, 6 unfinished children (GUI forks don't count), depth 2, cwd outside the project", async () => {
  const r = rig();
  createRoutes(r.api, r.sessions);
  assert.equal(code(await r.call("create_session", { prompt: "x", runtimeMode: "full-access" }, { runtimeMode: "auto" })), "PERMISSION_DENIED");
  assert.equal(code(await r.call("create_session", {})), "INVALID_ARGUMENT");
  assert.equal(code(await r.call("create_session", { prompt: "x", cwd: OTHER })), "PERMISSION_DENIED");
  assert.equal(code(await r.call("create_session", { prompt: "x", cwd: "src" })), undefined);
  const working = { chatSessionStatus: "running" as const };
  const kids = (n: number, agentCreated: boolean) => Array.from({ length: n }, (_, i) => tab(`kid${agentCreated ? "a" : "g"}${i}`, OWN, { ...working, lineage: { parentThreadId: "me", relation: "fork", createdAt: stamp(1), ...(agentCreated ? { agentCreated: true as const } : {}) } }));
  const full = rig({ sessions: [...tabs(), ...kids(6, true)] });
  createRoutes(full.api, full.sessions);
  const limited = await full.call("create_session", { prompt: "x" });
  assert.equal(code(limited), "DELEGATION_LIMIT");
  const gui = rig({ sessions: [...tabs(), ...kids(5, true), ...kids(4, false)] });
  createRoutes(gui.api, gui.sessions);
  assert.equal((await gui.call("create_session", { prompt: "x" })).isError, undefined, "GUI forks are the user's");
  const deep = rig({ sessions: tabs().map((s) => (s.id === "me" ? { ...s, lineage: { parentThreadId: "root", relation: "delegate" as const, createdAt: stamp(0), delegationDepth: 2, agentCreated: true as const } } : s)) });
  createRoutes(deep.api, deep.sessions);
  assert.equal(code(await deep.call("create_session", { prompt: "x" })), "DELEGATION_LIMIT");
});

test("create_session (ported from the old delegate_task): a child opened a moment ago counts before its summary shows a turn, one that never started stops counting after its grace; depth is counted up the open tabs; a chat with no project names one", async () => {
  const child = (id: string, createdAt: string) => tab(id, OWN, { createdAt, latestTurn: null, lineage: { parentThreadId: "me", relation: "delegate", createdAt: stamp(1), agentCreated: true } });
  // Six just opened, no turn on their summary yet: they hold their slots.
  const fresh = new Date().toISOString();
  const r = rig({ sessions: [...tabs().filter((s) => s.lineage?.parentThreadId !== "me"), ...Array.from({ length: 6 }, (_, i) => child(`kid${i}`, fresh))] });
  createRoutes(r.api, r.sessions);
  assert.equal(code(await r.call("create_session", { prompt: "x", delegate: true })), "DELEGATION_LIMIT");
  // Six that never started, opened more than the grace window ago: no slot held.
  const stale = new Date(Date.now() - 61_000).toISOString();
  const later = rig({ sessions: [...tabs().filter((s) => s.lineage?.parentThreadId !== "me"), ...Array.from({ length: 6 }, (_, i) => child(`old${i}`, stale))] });
  createRoutes(later.api, later.sessions);
  const room = await later.call("create_session", { prompt: "x", delegate: true, reply: "none" });
  assert.equal(room.isError, undefined, JSON.stringify(body(room)));
  // Lineage records from before `delegationDepth`: counted up the open tabs (me → d1 → d1f (a fork, not counted) → d2).
  const chain = [
    ...tabs().map((s) => (s.id === "me" ? { ...s, lineage: undefined } : s)),
    tab("d1", OWN, { lineage: { parentThreadId: "me", relation: "opened", createdAt: stamp(1), agentCreated: true } }),
    tab("d1f", OWN, { lineage: { parentThreadId: "d1", relation: "fork", createdAt: stamp(1), agentCreated: true } }),
    tab("d2", OWN, { lineage: { parentThreadId: "d1f", relation: "delegate", createdAt: stamp(1), agentCreated: true } })
  ];
  const deep = rig({ sessions: chain, threads: { d1: thread("d1", { head: head({ id: "d1", runtimeMode: "full-access" }) }), d2: thread("d2", { head: head({ id: "d2", runtimeMode: "full-access" }) }) } });
  createRoutes(deep.api, deep.sessions);
  assert.equal(code(await deep.call("create_session", { prompt: "more", delegate: true }, { threadId: "d2" })), "DELEGATION_LIMIT");
  const fine = await deep.call("create_session", { prompt: "fine", delegate: true, reply: "none" }, { threadId: "d1" });
  assert.equal(fine.isError, undefined, JSON.stringify(body(fine)));
  // A chat bound to no project opens a chat only where it names one.
  const homeless = rig();
  createRoutes(homeless.api, homeless.sessions);
  assert.equal(code(await homeless.call("create_session", { prompt: "x" }, { projectPath: "", workspace: "" })), "INVALID_ARGUMENT");
});

test("create_session and fork_session called at once: each counts the chats the others open, so neither cap is passed", async () => {
  const child = { chatSessionStatus: "running" as const, lineage: { parentThreadId: "me", relation: "opened" as const, createdAt: stamp(1), agentCreated: true as const } };
  const opening = (sessions: SessionSummary[]) => {
    const r = rig({ sessions });
    createRoutes(r.api, r.sessions);
    const open = () => {
      const created = tab("new", OWN, child);
      r.sessions.push(created);
      return created;
    };
    // The daemon takes its time to open a chat: the other calls go on meanwhile, as far as they may.
    const request = r.api.request.bind(r.api);
    r.api.request = async (method, path, opts) => {
      if (method === "POST") for (let i = 0; i < 200; i += 1) await new Promise((resolve) => setImmediate(resolve));
      return request(method, path, opts);
    };
    r.api.on("POST", "/api/sessions", () => ({ status: 200, body: open() }));
    r.api.on("POST", agentChatRoutes.fork("me"), () => ({ status: 200, body: { session: open(), strategy: "native", lineage: child.lineage } }));
    return r;
  };
  const kids = opening([...tabs(), ...Array.from({ length: 5 }, (_, i) => tab(`kid${i}`, OWN, child))]);
  const refusals = (results: CallToolResult[]) => results.map(code).filter((failure) => failure !== undefined);
  const sixth = await Promise.all([1, 2].map(() => kids.call("create_session", { prompt: "x" })));
  assert.deepEqual(refusals(sixth), ["DELEGATION_LIMIT"]);
  // 23 chats open in the project: one more fits, whoever asks.
  const crowded = opening([...tabs(), ...Array.from({ length: 19 }, (_, i) => tab(`tab${i}`, OWN))]);
  const last = await Promise.all([crowded.external("create_session", { project: "jaspersito/orquester", agent: "claude" }), crowded.call("create_session", { prompt: "x" }), crowded.call("fork_session", {})]);
  assert.deepEqual(refusals(last), ["SESSION_BUSY", "SESSION_BUSY"]);
});

test("create_session and fork_session cancelled while they wait their turn open nothing", async () => {
  const r = rig();
  createRoutes(r.api, r.sessions);
  const gate = () => {
    let open!: () => void;
    const opened = new Promise<void>((resolve) => { open = resolve; });
    return { open, opened };
  };
  const [sent, answer] = [gate(), gate()];
  const request = r.api.request.bind(r.api);
  r.api.request = async (method, path, opts) => {
    if (method === "POST" && path === "/api/sessions") {
      sent.open();
      await answer.opened;
    }
    return request(method, path, opts);
  };
  const opening = r.call("create_session", { prompt: "x", reply: "none" });
  await sent.opened;
  const abort = new AbortController();
  const waiting = [r.call("create_session", { prompt: "y" }, {}, abort.signal), r.call("fork_session", {}, {}, abort.signal)];
  // As far as they get before their turn.
  for (let i = 0; i < 200; i += 1) await new Promise((resolve) => setImmediate(resolve));
  abort.abort();
  answer.open();
  assert.equal((await opening).isError, undefined);
  assert.deepEqual((await Promise.all(waiting)).map(code), ["CANCELLED", "CANCELLED"]);
  assert.deepEqual([posted(r.api, "/api/sessions").length, posted(r.api, agentChatRoutes.fork("me")).length], [1, 0]);
});

test("create_session in another workspace: a boundary card showing the prompt; workflow-owned callers are denied; an inherited account gone falls back", async () => {
  const r = rig();
  createRoutes(r.api, r.sessions);
  const result = await r.call("create_session", { project: "beta/app", prompt: "Look at the API" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [card] = r.port.cards;
  assert.equal(card!.kind, "boundary");
  assert.match(JSON.stringify(card!.sections), /Look at the API/);
  assert.equal(code(await r.call("create_session", { project: "beta/app", prompt: "x" }, { workflowOwned: true })), "PERMISSION_DENIED");
  const gone = rig({ sessions: tabs().map((s) => (s.id === "me" ? { ...s, accountId: "acc-gone" } : s)) });
  createRoutes(gone.api, gone.sessions);
  const fallback = body(await gone.call("create_session", { prompt: "x" }));
  assert.equal(fallback.accountSource, "family-default");
  assert.match(fallback.accountNote, /not usable/);
});

test("create_session card: the permission mode shown is the one the chat will get (an unknown caller mode opens the narrowest); a broader mode is refused before any card", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  const shown = () => (r.port.cards.at(-1)!.sections[0] as { rows: { label: string; value: string }[] }).rows.find((row) => row.label === "Permission mode")!.value;
  // A mode this build does not know (a newer host's) reads as the narrowest: the card says so, and so does the launch.
  assert.equal(code(await r.call("create_session", { project: "jaspersito/orquester-3", prompt: "x", reply: "none" }, { runtimeMode: "bypass-everything" as never })), undefined);
  assert.equal(shown(), "approval-required");
  assert.equal(creates.at(-1)!.chat.runtimeMode, "approval-required");
  // A narrower mode named: shown as named.
  assert.equal(code(await r.call("create_session", { project: "beta/app", prompt: "x", runtimeMode: "auto", reply: "none" })), undefined);
  assert.equal(shown(), "auto");
  // A broader one: refused in scope, so the user never approves a card the call cannot honour.
  const cards = r.port.cards.length;
  assert.equal(code(await r.call("create_session", { project: "beta/app", prompt: "x", runtimeMode: "full-access" }, { runtimeMode: "auto" })), "PERMISSION_DENIED");
  assert.equal(r.port.cards.length, cards);
});

test("create_session card: names the Agent Profile the chat loads, Global when none is asked for, and the calling agent", async () => {
  const r = rig();
  r.api.on("GET", "/api/session-profiles", { status: 200, body: { profiles: [{ id: "prof-1", name: "Reviewer", description: "", revision: "1", preparation: [] }], errors: [] } });
  const creates = createRoutes(r.api, r.sessions);
  const shown = () => (r.port.cards.at(-1)!.sections[0] as { rows: { label: string; value: string }[] }).rows.find((row) => row.label === "Agent Profile")?.value;
  const named = await r.call("create_session", { project: "beta/app", prompt: "Review it", profile: "Reviewer" });
  assert.equal(named.isError, undefined, JSON.stringify(body(named)));
  assert.equal(shown(), "Reviewer");
  assert.equal(creates[0]!.profileId, "prof-1");
  assert.equal(code(await r.call("create_session", { project: "beta/app", prompt: "Again" }, { agentId: "antigravity" })), undefined);
  assert.equal(shown(), "Global");
  assert.equal(creates[1]!.profileId, undefined);
  assert.match(r.port.cards.at(-1)!.title, /^Antigravity wants to open a chat/);
});

test("create_session from an external client: project required, full-access by default, no lineage, reply none by default", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  assert.equal(code(await r.external("create_session", { agent: "claude" })), "INVALID_ARGUMENT");
  const result = await r.external("create_session", { project: "jaspersito/orquester", agent: "claude", prompt: "hello" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [req] = creates;
  assert.equal(req!.chat.runtimeMode, "full-access");
  assert.equal(req!.chat.lineage, undefined);
  assert.equal(body(result).accountSource, "family-default");
  assert.equal(body(result).session.id, "new");
  const [first] = posted(r.api, "/api/sessions/new/turn");
  assert.equal(first!.input, "hello", "no provenance header from an external client");
  assert.equal(first!.causedBy, undefined);
});

// ---------------------------------------------------------------------------
// fork_session, merge_back_session
// ---------------------------------------------------------------------------

test("fork_session from a chat forks itself by default, marked agentCreated, finished turns only", async () => {
  const r = rig({ threads: { me: thread("me", { head: head({ id: "me", runtimeMode: "full-access" }), turns: [turn(), turn({ turnId: "t2", turnCount: 2, state: "running", completedAt: null })] }) } });
  r.api.on("POST", agentChatRoutes.fork("me"), { status: 200, body: { session: tab("f2", OWN, { title: "Implement auth (fork)" }), strategy: "native", lineage: { parentThreadId: "me", relation: "fork", createdAt: stamp(1), agentCreated: true } } });
  const result = await r.call("fork_session", { throughTurn: 1 });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const [req] = posted(r.api, agentChatRoutes.fork("me"));
  assert.equal(req!.agentCreated, true);
  assert.equal(req!.turnId, "t1");
  assert.deepEqual(body(result).threadRef, { threadId: "f2", title: "Implement auth (fork)", relation: "fork" });
  assert.equal(code(await r.call("fork_session", { throughTurn: 2 })), "INVALID_ARGUMENT", "the running turn is not part of a fork");
  assert.equal(code(await r.external("fork_session", {})), "INVALID_ARGUMENT", "external callers name the session");
});

test("merge_back_session: forks only — a delegate is told its final reply goes back by itself; a fork merges with its exchange", async () => {
  const r = rig();
  r.api.on("POST", agentChatRoutes.mergeBack("fork"), { status: 200, body: { parentSessionId: "me", delivery: "queued", mergeId: "m1" } });
  const delegate = await r.call("merge_back_session", { text: "done" }, { threadId: "task", title: "My task" });
  assert.equal(code(delegate), "INVALID_ARGUMENT");
  assert.match(body(delegate).message, /delivered to your parent automatically/);
  assert.equal(code(await r.call("merge_back_session", { text: "done" })), "INVALID_ARGUMENT", "a chat with no parent");
  assert.equal(code(await r.call("merge_back_session", { sessionId: "fork", text: "done" })), "PERMISSION_DENIED", "only as itself");
  const merged = await r.call("merge_back_session", { text: "Use B." }, { threadId: "fork", title: "My fork", exchange: { id: "ex-4", hop: 4 } });
  assert.equal(merged.isError, undefined, JSON.stringify(body(merged)));
  const [req] = posted(r.api, agentChatRoutes.mergeBack("fork"));
  assert.equal(req!.text, "Use B.");
  assert.deepEqual(req!.causedBy, { threadId: "fork", exchangeId: "ex-4", hop: 5 });
  assert.deepEqual(body(merged).threadRef, { threadId: "me", title: "Implement auth", relation: "parent" });
  // External: a delegate is refused too; mergeId + action act on a queued delivery.
  assert.equal(code(await r.external("merge_back_session", { sessionId: "task" })), "INVALID_ARGUMENT");
  r.api.on("POST", agentChatRoutes.mergeBackItem("me", "m1"), { status: 200, body: { mergeId: "m1", outcome: "discarded" } });
  assert.deepEqual(body(await r.call("merge_back_session", { mergeId: "m1", action: "discard" })), { mergeId: "m1", outcome: "discarded" });
  assert.equal(code(await r.call("merge_back_session", { mergeId: "m1" })), "INVALID_ARGUMENT");
});

test("plan carries on for create_session: a planning caller's first turn plans; an agent with no plan mode is refused before any tab opens", async () => {
  const r = rig();
  const creates = createRoutes(r.api, r.sessions);
  const planned = await r.call("create_session", { prompt: "Plan the migration" }, { planning: true });
  assert.equal(planned.isError, undefined, JSON.stringify(body(planned)));
  assert.equal(body(planned).planMode, true);
  const [turnBody] = posted(r.api, "/api/sessions/new/turn");
  assert.equal(turnBody!.interactionMode, "plan", "the first turn plans");
  assert.equal(creates.length, 1);
  // Codex has no plan mode: refused before the tab is created or anything is posted.
  const fresh = rig();
  const none = createRoutes(fresh.api, fresh.sessions);
  const refused = await fresh.call("create_session", { agent: "codex", prompt: "Plan it" }, { planning: true });
  assert.equal(code(refused), "PERMISSION_DENIED");
  assert.match(body(refused).message, /plan mode/);
  assert.equal(none.length, 0, "no tab opened");
  assert.equal(fresh.api.calls.filter((c) => c.method === "POST").length, 0, "nothing posted");
});

test("plan carries on for merge_back_session: a planning fork's merge plans; a parent with no plan mode is refused; the parent's turn is under the turn policy", async () => {
  const sessions = [
    ...tabs(),
    tab("cfork", OWN, { title: "Codex fork", lineage: { parentThreadId: "peer", relation: "fork", createdAt: stamp(1), agentCreated: true } })
  ];
  const r = rig({ sessions });
  r.api.on("POST", agentChatRoutes.mergeBack("fork"), { status: 200, body: { parentSessionId: "me", delivery: "sent", mergeId: "m1", seq: 3 } });
  r.api.on("POST", agentChatRoutes.mergeBack("cfork"), { status: 200, body: { parentSessionId: "peer", delivery: "sent", mergeId: "m2", seq: 4 } });
  const planned = await r.call("merge_back_session", { text: "Plan: use B." }, { threadId: "fork", title: "My fork", planning: true });
  assert.equal(planned.isError, undefined, JSON.stringify(body(planned)));
  assert.equal(posted(r.api, agentChatRoutes.mergeBack("fork"))[0]!.interactionMode, "plan");
  // The parent runs Codex: no plan mode, so a planning fork's result cannot be merged into it now.
  const noPlan = await r.call("merge_back_session", { text: "Plan: use B." }, { threadId: "cfork", title: "Codex fork", planning: true });
  assert.equal(code(noPlan), "PERMISSION_DENIED");
  assert.match(body(noPlan).message, /plan mode/);
  assert.equal(posted(r.api, agentChatRoutes.mergeBack("cfork")).length, 0);
  // The merge causes a turn in the parent (causesTurnIn: [parent]): a parent broader than the fork is refused.
  const before = posted(r.api, agentChatRoutes.mergeBack("fork")).length;
  const broader = await r.call("merge_back_session", { text: "Use B." }, { threadId: "fork", title: "My fork", runtimeMode: "approval-required" });
  assert.equal(code(broader), "PERMISSION_DENIED");
  assert.match(body(broader).message, /broader/);
  assert.equal(posted(r.api, agentChatRoutes.mergeBack("fork")).length, before, "nothing posted");
});

// ---------------------------------------------------------------------------
// wait_for_session
// ---------------------------------------------------------------------------

test("wait_for_session from a chat: an idle session returns at once with its reply; another project's below its rights has none", async () => {
  const r = rig();
  const own = await r.call("wait_for_session", { sessionId: "peer" });
  assert.equal(own.isError, undefined, JSON.stringify(body(own)));
  assert.equal(body(own).notice, UNTRUSTED_NOTICE);
  assert.equal(body(own).state, "idle");
  assert.equal(body(own).reply, "reply of peer");
  assert.equal(body(own).timedOut, false);
  assert.deepEqual(body(own).threadRef, { threadId: "peer", title: "Peer", relation: "thread" });
  const near = await r.call("wait_for_session", { sessionId: "near" }, { runtimeMode: "auto-accept-edits" });
  assert.equal(near.isError, undefined, JSON.stringify(body(near)));
  assert.equal(body(near).reply, undefined);
  assert.equal(body(near).contentOmitted, true);
  assert.equal(body(near).notice, undefined);
  assert.equal(r.port.cards.length, 0, "a same-workspace metadata read never cards");
  assert.equal(code(await r.call("wait_for_session", { sessionId: "me" })), "PERMISSION_DENIED");
});

test("wait_for_session: an empty final reply says so; several sessions return when one settles; WAIT_CYCLE across projects", async () => {
  const empty = rig({ threads: { peer: thread("peer", { items: [message("user", "go")] }) } });
  const out = body(await empty.call("wait_for_session", { sessionId: "peer" }));
  assert.equal(out.emptyReply, true);
  assert.equal(typeof out.hint, "string");
  const busy = (id: string) => thread(id, { head: head({ id, session: { status: "running", activeTurnId: "t1" } }), turns: [turn({ state: "running", completedAt: null })] });
  const several = rig({ threads: { peer: busy("peer") } });
  const many = body(await several.call("wait_for_session", { sessionIds: ["peer", "task"] }));
  assert.deepEqual(many.sessions.map((s: { sessionId: string; state: string }) => [s.sessionId, s.state]), [["peer", "working"], ["task", "idle"]]);
  const release = registerWait("far", "me");
  try {
    assert.equal(code(await several.call("wait_for_session", { sessionId: "far" })), "WAIT_CYCLE");
  } finally {
    release();
  }
});

// ---- The chat's blocking wait on a working chat (watch.ts settleWait → wait.ts waitWhileWorking), ported from the old thread_wait tests ----

const working = (id: string) => thread(id, { head: head({ id, session: { status: "running", activeTurnId: "t2" } }), turns: [turn(), turn({ turnId: "t2", turnCount: 2, state: "running", completedAt: null })] });
/** Resolves when the next bus listener subscribes: the wait has started watching (a barrier, not a sleep). */
function nextSubscription(api: FakeDaemonApi): Promise<void> {
  const subscribe = api.subscribe.bind(api);
  return new Promise<void>((resolve) => {
    api.subscribe = (listener) => {
      api.subscribe = subscribe;
      const off = subscribe(listener);
      resolve();
      return off;
    };
  });
}

test("wait_for_session from a chat on a working chat: the bus ends the wait when it settles; the wait is registered while it lasts and released after", async () => {
  const r = rig({ threads: { peer: working("peer") } });
  // The wait has read the target as working once it is watching the bus and has read its thread.
  let readWorking!: () => void;
  const seenWorking = new Promise<void>((resolve) => { readWorking = resolve; });
  r.api.on("GET", agentChatRoutes.thread("peer"), () => {
    const current = r.threads.peer!;
    if (current.head.session.status === "running") readWorking();
    return { status: 200, body: { kind: "snapshot", thread: current } };
  });
  const watching = nextSubscription(r.api);
  const pending = r.call("wait_for_session", { sessionId: "peer", timeoutSeconds: 600 });
  await watching;
  await seenWorking;
  assert.equal(waitsOn("me", "peer"), true, "registered: a reverse wait would be a cycle");
  assert.throws(() => registerWait("peer", "me"), (e: { code: string }) => e.code === "WAIT_CYCLE");
  r.threads.peer = thread("peer", { items: [message("user", "go", { turnId: "t2" }), message("assistant", "Done: 3 issues.", { turnId: "t2" })], turns: [turn(), turn({ turnId: "t2", turnCount: 2 })] });
  r.api.emit(busEvent("session.updated", { ...tab("peer", OWN, { title: "Peer", refId: "codex" }) }));
  const result = await pending;
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.equal(body(result).state, "idle");
  assert.equal(body(result).reply, "Done: 3 issues.");
  assert.equal(body(result).timedOut, false);
  assert.equal(r.api.listenerCount(), 0, "the bus listener is removed");
  assert.equal(waitsOn("me", "peer"), false, "released once it ended");
  registerWait("peer", "me")();
});

test("wait_for_session from a chat: a cancelled wait is CANCELLED at once — listeners removed, nothing posted, the wait released", async () => {
  const r = rig({ threads: { peer: working("peer") } });
  const abort = new AbortController();
  const watching = nextSubscription(r.api);
  const pending = r.call("wait_for_session", { sessionId: "peer", timeoutSeconds: 600 }, {}, abort.signal);
  await watching;
  abort.abort();
  const result = await pending;
  assert.equal(code(result), "CANCELLED");
  assert.equal(r.api.listenerCount(), 0);
  assert.equal(r.api.calls.filter((c) => c.method === "POST").length, 0, "the other chat is untouched");
  assert.equal(waitsOn("me", "peer"), false);
  registerWait("peer", "me")();
});

test("wait_for_session from a chat: a timeout says timedOut and never stops the other chat", async () => {
  let t = Date.parse("2026-09-22T12:00:00.000Z");
  const r = rig({ threads: { peer: working("peer") }, now: () => (t += 3_600_000) });
  const result = await r.call("wait_for_session", { sessionId: "peer", timeoutSeconds: 1 });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.equal(body(result).timedOut, true);
  assert.equal(body(result).state, "working");
  assert.equal(r.api.calls.filter((c) => c.method === "POST").length, 0, "no interrupt, nothing posted");
  assert.equal(r.api.listenerCount(), 0);
  assert.equal(waitsOn("me", "peer"), false);
});

test("wait_for_session from an external client: attention after the cursor, timeoutSeconds, and a single session's state and reply", async () => {
  const flagged = tab("peer", OWN, { title: "Peer", activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(7) } });
  const r = rig({ sessions: [...tabs().filter((s) => s.id !== "peer"), flagged] });
  const result = await r.external("wait_for_session", { sessionId: "peer", after: stamp(1), timeoutSeconds: 1 });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.equal(body(result).cursor, stamp(7));
  assert.equal(body(result).state, "idle");
  assert.equal(body(result).reply, "reply of peer");
  assert.equal(code(await r.external("wait_for_session", { sessionId: "peer", project: "x/y" })), "INVALID_ARGUMENT");
  assert.equal(code(await r.external("wait_for_session", { timeoutMs: 1_000 })), "INVALID_ARGUMENT", "timeoutMs is gone");
});

test("external fork_session and merge_back_session: a fork through a turn is nobody's child, a merge-back answers its delivery, and mergeId + action passes the host's refusal", async () => {
  const r = rig({ sessions: [...tabs(), tab("f9", OWN)], threads: { peer: thread("peer", { turns: [turn({ turnId: "t1" }), turn({ turnId: "t2", turnCount: 2 })] }) } });
  r.api.on("POST", agentChatRoutes.fork("peer"), { status: 200, body: { session: tab("f9", OWN), strategy: "native", lineage: { parentThreadId: "peer", relation: "fork", createdAt: stamp(1) } } });
  const forked = await r.external("fork_session", { sessionId: "peer", throughTurn: 1, title: "B" });
  assert.equal(forked.isError, undefined, JSON.stringify(body(forked)));
  assert.equal(body(forked).strategy, "native");
  assert.equal(body(forked).session.id, "f9");
  const [req] = posted(r.api, agentChatRoutes.fork("peer"));
  assert.equal(req!.turnId, "t1");
  assert.equal(req!.role, "assistant");
  assert.equal(req!.agentCreated, undefined, "an external client's fork is nobody's child");
  r.api.on("POST", agentChatRoutes.mergeBack("fork"), { status: 200, body: { parentSessionId: "me", delivery: "sent", mergeId: "m2", seq: 4 } });
  assert.deepEqual(body(await r.external("merge_back_session", { sessionId: "fork", text: "Use B." })), { parentSessionId: "me", delivery: "sent", mergeId: "m2", seq: 4 });
  assert.equal(posted(r.api, agentChatRoutes.mergeBack("fork"))[0]!.causedBy, undefined);
  r.api.on("POST", agentChatRoutes.mergeBackItem("me", "m2"), { status: 409, body: { error: { code: "TARGET_BUSY", message: "It is working." } } });
  assert.equal(code(await r.external("merge_back_session", { sessionId: "me", mergeId: "m2", action: "deliver" })), "TARGET_BUSY");
});

// ---------------------------------------------------------------------------
// Working directories by real path, and waits that fail or are cancelled
// ---------------------------------------------------------------------------

test("cwd containment is by real paths: a link out of the sandbox or into another project is refused, for both audiences", async () => {
  const r = rig();
  createRoutes(r.api, r.sessions);
  const external = await r.external("create_session", { project: "jaspersito/orquester", agent: "claude", cwd: "escape" });
  assert.equal(code(external), "PATH_NOT_ALLOWED");
  const sideways = await r.external("create_session", { project: "jaspersito/orquester", agent: "claude", cwd: "sidestep" });
  assert.equal(code(sideways), "PERMISSION_DENIED");
  // A chat: the gate classifies the link by its target (outside → denied), and the tool re-checks.
  assert.equal(code(await r.call("create_session", { prompt: "x", cwd: "escape" })), "PERMISSION_DENIED");
  assert.equal(code(await r.call("create_session", { prompt: "x", cwd: "sidestep" })), "PERMISSION_DENIED");
  assert.equal(posted(r.api, "/api/sessions").length, 0, "no tab was opened");
  // A project directory that links out of the sandbox is no project to the gate (never the lexical path).
  const linked = rig({ sessions: [...tabs(), tab("odd", join(WS, "jaspersito/linked"))] });
  assert.equal(code(await linked.call("wait_for_session", { sessionId: "odd" })), "PERMISSION_DENIED");
});

test("a reply the waiter took whose result never reached the provider is released, so it comes again as a message", async () => {
  const r = rig();
  replyRoutes(r.api, "peer");
  // The release route is the receipt the test waits on (no event-loop counting).
  let releasedOnce!: () => void;
  const released = new Promise<void>((resolve) => { releasedOnce = resolve; });
  r.api.on("POST", agentChatRoutes.replySubscriptionRelease("peer", "sub-1"), () => {
    releasedOnce();
    return { status: 200, body: { released: true, state: "done" } };
  });
  let undelivered!: (value: boolean) => void;
  const delivered = new Promise<boolean>((resolve) => { undelivered = resolve; });
  const result = await r.call("send_message", { sessionId: "peer", text: "hi" }, { delivered });
  assert.equal(body(result).reply, "Found 3 issues.");
  assert.equal(posted(r.api, agentChatRoutes.replySubscriptionRelease("peer", "sub-1")).length, 0, "nothing released while the result may still arrive");
  undelivered(false);
  await released;
  assert.equal(r.api.calls.filter((c) => c.path === agentChatRoutes.replySubscriptionRelease("peer", "sub-1")).length, 1);
});

test("an external wait uploads nothing for a message that is never sent, and posts nothing once cancelled", async () => {
  const busy = thread("peer", { head: head({ id: "peer", session: { status: "running", activeTurnId: "t1" } }), turns: [turn({ state: "running", completedAt: null })] });
  // Every read of the busy chat takes longer than the wait's timeout.
  let clock = Date.parse("2026-09-22T12:00:00.000Z");
  const r = rig({ now: () => clock });
  r.api.on("GET", agentChatRoutes.thread("peer"), () => {
    clock += 2_000;
    return { status: 200, body: { kind: "snapshot", thread: busy } };
  });
  r.api.on("POST", "/api/sessions/peer/turn", { status: 409, body: { error: { code: "TURN_NOT_IDLE", message: "working" } } });
  const timedOut = await r.external("send_message", { sessionId: "peer", text: "see", timeoutSeconds: 1, attachments: [{ name: "a.png", base64: Buffer.from("png").toString("base64") }] });
  assert.equal(body(timedOut).sent, false);
  assert.equal(r.api.uploads.length, 0, "no orphaned upload");
  assert.equal(posted(r.api, "/api/sessions/peer/turn").length, 0);
  // Cancelled while it waits for the session after a refused post: no further post, ever.
  const later = rig({ threads: { peer: busy } });
  let refused!: () => void;
  const firstPost = new Promise<void>((resolve) => { refused = resolve; });
  later.api.on("POST", "/api/sessions/peer/turn", () => { refused(); return { status: 409, body: { error: { code: "TURN_NOT_IDLE", message: "working" } } }; });
  const controller = new AbortController();
  const running = later.external("send_message", { sessionId: "peer", text: "hi", timeoutSeconds: 60 }, controller.signal);
  await firstPost;
  controller.abort();
  later.threads.peer = thread("peer");
  later.api.emit(busEvent("session.updated", later.sessions.find((s) => s.id === "peer")));
  const cancelled = await running;
  assert.equal(cancelled.isError, true);
  assert.equal(posted(later.api, "/api/sessions/peer/turn").length, 1, "the one refused post only");
});

test("a failed wait is worded by why: a message follows only for WAIT_CYCLE / HOST_UNAVAILABLE; another wait or a gone subscription says so", async () => {
  const cases: [number, string, boolean, RegExp][] = [
    [409, "WAIT_CYCLE", true, /delivered to you as a new message/],
    [503, "HOST_UNAVAILABLE", true, /delivered to you as a new message/],
    [409, "COMMAND_REJECTED", false, /another wait of this chat already holds its reply/],
    [404, "THREAD_NOT_FOUND", false, /No reply will come here/],
    [403, "PERMISSION_DENIED", false, /unknown/]
  ];
  for (const [status, failure, notify, hint] of cases) {
    const r = rig();
    r.api.on("POST", agentChatRoutes.replySubscriptions("peer"), { status: 200, body: { subscriptionId: "sub-1", commandId: "cmd-1", delivery: "queued", queueEntryId: "cmd-1" } });
    r.api.on("POST", agentChatRoutes.replySubscriptionWait("peer", "sub-1"), { status, body: { error: { code: failure, message: "nope" } } });
    const out = body(await r.call("send_message", { sessionId: "peer", text: "hi" }));
    assert.equal(out.willNotify, notify, failure);
    assert.equal(out.delivery, "queued", failure);
    assert.match(out.hint, hint, failure);
    assert.match(out.hint, /not send it again|before sending again/, failure);
    if (!notify) assert.doesNotMatch(out.hint, /will be delivered/, failure);
  }
});

// ---------------------------------------------------------------------------
// A chat that would give a box an account it does not use yet
// ---------------------------------------------------------------------------

/** OWN is a project box; a chat on it has token.get for what a session there uses, as `boxUsesAccount` says. */
function boxRig() {
  const r = rig();
  const account = (id: string, agent: string, label: string) => ({ id, agent, label, email: null, plan: null, needsReauth: false, createdAt: stamp(0), importedAt: stamp(0) });
  r.api.on("GET", "/api/agent-accounts", { status: 200, body: { accounts: [account("acc-1", "claude", "work"), account("acc-2", "claude", "side"), account("cx-1", "codex", "codex one")], defaults: { claude: "acc-1", codex: "cx-1", grok: null } } });
  const uses = (boxProject: string) => (accountId: string) => r.sessions.some((s) => s.projectPath === boxProject && s.accountId === accountId);
  Object.assign(r.api, {
    boxesOfChat: ({ projectPath, threadId }: { projectPath: string; threadId?: string }) => [
      ...(projectPath === OWN ? [{ boxId: "box-1", label: "orquester", usesAccount: uses(OWN) }] : []),
      ...(threadId === "near" ? [{ boxId: "tmp-1", label: "Hetzner · CX22", usesAccount: (accountId: string) => r.sessions.some((s) => s.id === "near" && s.accountId === accountId) }] : [])
    ]
  });
  return { ...r, creates: createRoutes(r.api, r.sessions) };
}

const cardRows = (r: ReturnType<typeof boxRig>) => r.port.cards[0]!.sections.flatMap((section) => (section.kind === "fields" ? section.rows : []));

test("create_session with an account new to the box: a spend card in Full access naming account and VM, no grant, and the approved id runs", async () => {
  const r = boxRig();
  const result = await r.call("create_session", { prompt: "go", accountId: "acc-2" });
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  const card = r.port.cards[0]!;
  assert.deepEqual([card.kind, card.family, card.grantOptions], ["spend", "accounts", []]);
  assert.ok(cardRows(r).some((row) => row.value === "side") && cardRows(r).some((row) => row.value === "orquester"));
  assert.ok(card.sections.some((section) => section.kind === "warning" && section.text.includes("can read this login")));
  assert.equal(r.port.grantQueries.length, 0);
  assert.equal(r.creates[0]!.chat.accountId, "acc-2");
  assert.equal(r.creates[0]!.accountId, "acc-2");
});

test("create_session on a box: an account already in use opens no card, inherited or named; a host project is unaffected", async () => {
  const r = boxRig();
  assert.equal((await r.call("create_session", { prompt: "go" })).isError, undefined);
  assert.equal((await r.call("create_session", { prompt: "go", accountId: "acc-1" })).isError, undefined);
  assert.equal((await r.call("create_session", { prompt: "go", project: SAME, accountId: "acc-2" })).isError, undefined);
  assert.equal(r.creates.length, 3);
  assert.equal(r.port.cards.filter((card) => card.kind === "spend").length, 0);
});

test("create_session resolves the account before the card: the default a call names none for, and one a host chat targets a box with", async () => {
  const fromBox = boxRig();
  assert.equal((await fromBox.call("create_session", { prompt: "go", agent: "codex", model: "gpt-5" })).isError, undefined);
  assert.equal(fromBox.port.cards[0]!.family, "accounts");
  assert.ok(cardRows(fromBox).some((row) => row.value === "codex one"));
  assert.ok(fromBox.port.cards[0]!.sections.some((section) => section.kind === "warning" && section.text.includes("Codex tokens last about 10 days")));
  assert.equal(fromBox.creates[0]!.chat.accountId, "cx-1", "the pinned default, not whatever is default later");

  const fromHost = boxRig();
  const caller = { threadId: "near", projectPath: SAME, cwd: SAME };
  assert.equal((await fromHost.call("create_session", { prompt: "go", project: OWN, accountId: "acc-2" }, caller)).isError, undefined);
  assert.deepEqual([fromHost.port.cards[0]!.kind, fromHost.port.cards[0]!.family], ["spend", "accounts"]);
});

test("create_session with a new account: nothing launches when denied, while planning, for a workflow's chat in another project, or if run is reached without a card", async () => {
  const denied = boxRig();
  denied.port.answerWith({ outcome: "denied", approvalId: "" });
  assert.equal(code(await denied.call("create_session", { prompt: "go", accountId: "acc-2" })), "APPROVAL_DENIED");
  assert.equal(denied.creates.length, 0);

  const planning = boxRig();
  const refused = await planning.call("create_session", { prompt: "go", accountId: "acc-2" }, { planning: true });
  assert.equal(code(refused), "PERMISSION_DENIED");
  assert.match(body(refused).message, /quota/);
  assert.equal(planning.port.cards.length, 0);

  const owned = boxRig();
  const caller = { threadId: "near", projectPath: SAME, cwd: SAME, workflowOwned: true };
  assert.equal(code(await owned.call("create_session", { prompt: "go", project: OWN, accountId: "acc-2" }, caller)), "PERMISSION_DENIED");
  assert.equal(owned.port.cards.length, 0);

  const direct = boxRig();
  const ctx = (approval?: { outcome: "approved"; approvalId: string; pins: Record<string, string> }) => ({
    api: direct.api, signal: new AbortController().signal, now: Date.now,
    caller: testCaller({ title: "Implement auth", projectPath: OWN, workspace: "jaspersito", cwd: OWN, runtimeMode: "full-access" }),
    turn: { interactionMode: "default", provenance: (_origin: string, text: string) => text },
    ...(approval ? { approval } : {})
  });
  await assert.rejects(Promise.resolve(toolByName("create_session", "chat")!.run({ prompt: "go", accountId: "acc-2" } as never, ctx() as never)), (error: { code?: string }) => error.code === "PERMISSION_DENIED");
  assert.equal(direct.creates.length, 0);
});

test("a legacy alias of create_session opens the same card", async () => {
  const r = boxRig();
  const result = await executeToolCall(
    { approvals: r.port, lookup: (name: string) => chatToolByName(name), newId: () => "ex-new" },
    { name: "thread_create", arguments: { prompt: "go", accountId: "acc-2" } },
    { caller: testCaller({ title: "t", projectPath: OWN, workspace: "jaspersito", cwd: OWN, runtimeMode: "full-access" }), api: r.api, signal: new AbortController().signal }
  );
  assert.equal(result.isError, undefined, JSON.stringify(body(result)));
  assert.equal(r.port.cards[0]!.family, "accounts");
  assert.equal(r.creates[0]!.chat.accountId, "acc-2");
});

test("fork_session: another account or another agent's default new to the box needs the card and runs as pinned; the original's own opens none", async () => {
  const r = boxRig();
  const forks: Record<string, any>[] = [];
  r.api.on("POST", agentChatRoutes.fork("me"), ({ body: b }) => {
    forks.push(b as Record<string, any>);
    return { status: 200, body: { session: tab("f1", OWN), strategy: "native", lineage: { parentThreadId: "me", relation: "fork", createdAt: stamp(1) } } };
  });
  assert.equal((await r.call("fork_session", {})).isError, undefined);
  assert.equal(r.port.cards.filter((card) => card.kind === "spend").length, 0);
  assert.equal((await r.call("fork_session", { accountId: "acc-2" })).isError, undefined);
  assert.deepEqual([r.port.cards.at(-1)!.kind, r.port.cards.at(-1)!.family], ["spend", "accounts"]);
  assert.equal(forks.at(-1)!.accountId, "acc-2");
  assert.equal((await r.call("fork_session", { agent: "codex", model: "gpt-5" })).isError, undefined);
  assert.equal(r.port.cards.filter((card) => card.family === "accounts").length, 2);
  assert.equal(forks.at(-1)!.accountId, "cx-1");
});

test("update_session: switching a child to an account new to its box needs the card; one in use does not; a temporary box's owner counts", async () => {
  const r = boxRig();
  const switches: Record<string, any>[] = [];
  for (const id of ["task", "near"]) r.api.on("POST", agentChatRoutes.account(id), ({ body: b }) => {
    switches.push({ id, ...(b as Record<string, any>) });
    return { status: 200, body: { seq: 3 } };
  });
  r.sessions.find((s) => s.id === "near")!.lineage = { parentThreadId: "me", relation: "opened", createdAt: stamp(1), agentCreated: true };
  assert.equal((await r.call("update_session", { sessionId: "task", accountId: "acc-1" })).isError, undefined);
  assert.equal(r.port.cards.filter((card) => card.family === "accounts").length, 0);
  assert.equal((await r.call("update_session", { sessionId: "task", accountId: "acc-2" })).isError, undefined);
  assert.equal(r.port.cards.filter((card) => card.family === "accounts").length, 1);
  assert.equal((await r.call("update_session", { sessionId: "near", accountId: "acc-2" })).isError, undefined, "a host chat that owns a temporary box");
  assert.equal(r.port.cards.filter((card) => card.family === "accounts").length, 2);
  assert.deepEqual(switches.map((entry) => [entry.id, entry.accountId]), [["task", "acc-1"], ["task", "acc-2"], ["near", "acc-2"]]);
  r.port.answerWith({ outcome: "denied", approvalId: "" });
  assert.equal(code(await r.call("update_session", { sessionId: "task", accountId: "cx-1" })), "INVALID_ARGUMENT", "another family's account is refused before any card");
});
