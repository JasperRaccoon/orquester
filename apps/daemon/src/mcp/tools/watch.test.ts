/**
 * `wait_for_session` for an external caller (full trust; a timeout is `timeoutSeconds`): flagged sessions after the cursor, newest
 * attention first; `after` defaults to now; the session and project filters; argument checks
 * before any lookup. A wait that must time out runs on a clock that jumps an hour per read (no real
 * waiting). A chat's wait with `after` marks another chat's words as untrusted.
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp,mkdir,realpath,rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { z } from "zod";
import { busEvent,FakeDaemonApi } from "../testing.ts";
import { agentChatRoutes,UNTRUSTED_NOTICE } from "@orquester/api/agent-chat";
import { chatSummary,head,message,snapshot,stamp,turn } from "../fixtures.ts";
import type { CallContext,ThreadCaller } from "../catalog/contract.ts";
import { audienceSchema } from "../executor.ts";
import { waitForSessionTool } from "./watch.ts";

/** The external tool, its arguments parsed as the executor parses them (defaults applied). */
const tool = {
  input: waitForSessionTool.input,
  run: (args: Record<string, unknown>, ctx: CallContext) =>
    waitForSessionTool.run(audienceSchema(waitForSessionTool, "external").parse(args) as never, ctx) as Promise<Record<string, unknown>>
};
const registry = { shells: [], ides: [], fileExplorers: [], browsers: [], agents: [{ id: "claude", kind: "agent", name: "Claude Code", bin: ["claude"], enabled: true, installState: "idle", chat: { adapter: "claude" } }] };
const NOW = Date.parse("2026-09-22T12:00:00.000Z");
/** A clock that jumps an hour on every read: a wait measured by it is over at its first check. */
const racing = () => { let t = NOW; return () => (t += 3_600_000); };
function ctx(api: FakeDaemonApi, now: () => number = () => NOW): CallContext {
  return { api, signal: new AbortController().signal, now, caller: { kind: "external" }, turn: { interactionMode: "default", provenance: (_origin, text) => text } };
}
function api(sessions: unknown[]) {
  return new FakeDaemonApi().on("GET", "/api/sessions", { status: 200, body: sessions }).on("GET", "/api/registry", { status: 200, body: registry })
    .on("GET", "/api/agent-accounts", { status: 200, body: { accounts: [], defaults: {} } }).on("GET", "/api/agent/providers", { status: 503, body: null });
}
const ids = (r: Record<string, unknown>) => (r.sessions as { id: string }[]).map((s) => s.id);

test("wait_for_session returns flagged sessions after the cursor, newest first, with a new cursor", async () => {
  const a = chatSummary({ id: "a", activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(5) } });
  const b = chatSummary({ id: "b", hasPendingApprovals: true, activity: { state: "waiting", attention: "needs-input", lastOutputAt: null, needsAttentionAt: stamp(7) } });
  const r = await tool.run({ after: stamp(1), timeoutSeconds: 1 }, ctx(api([a, b])));
  assert.deepEqual((r.sessions as { id: string; reason: string }[]).map((s) => [s.id, s.reason]), [["b", "approval"], ["a", "completed"]]);
  assert.equal(r.cursor, stamp(7)); assert.equal(r.timedOut, false);
});

test("wait_for_session orders by the attention instant, newest first, a tie going to the newer tab", async () => {
  const older = chatSummary({ id: "older", createdAt: stamp(0), activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(6) } });
  const newer = chatSummary({ id: "newer", createdAt: stamp(2), activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(6) } });
  // 2026-09-21T23:00:05Z: the oldest instant of the three, yet the greatest string.
  const offset = chatSummary({ id: "offset", activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: "2026-09-22T01:00:05.000+02:00" } });
  const r = await tool.run({ after: "2026-09-21T00:00:00.000Z", timeoutSeconds: 1 }, ctx(api([offset, older, newer])));
  assert.deepEqual(ids(r), ["newer", "older", "offset"]);
  assert.equal(r.cursor, stamp(6));
});

test("wait_for_session defaults `after` to now, honours session and project filters, and rejects both", async (t) => {
  const stale = chatSummary({ id: "a", activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(5) } });
  assert.equal((await tool.run({ timeoutSeconds: 1 }, ctx(api([stale]), racing()))).timedOut, true, "an old finish before `now` does not count");
  const fresh = { ...stale, activity: { ...stale.activity!, needsAttentionAt: "2026-09-22T12:00:01.000Z" } };
  // A barrier, not a sleep: the watch subscribes before its first read, so the first read made while a
  // listener is registered is the watch's own. That read still returns the stale list, so only the bus
  // event can end the wait before its timeout. The barrier resumes this test BEFORE that read answers, so
  // the event lands while the watch holds no session yet. A `session.updated` carries the whole summary,
  // which the watch takes as it comes; a `session.activity` carries only the activity, which counts because
  // the watch merges activity published during a read into what that read returns (wait.ts) — the next
  // test emits that one. The list turns fresh for the settle window's re-read, which confirms the hit.
  let watching!: () => void;
  const subscribed = new Promise<void>((resolve) => { watching = resolve; });
  const live: FakeDaemonApi = api([stale]).on("GET", "/api/sessions", () => { if (live.listenerCount() > 0) watching(); return { status: 200, body: [stale] }; });
  const p = tool.run({ sessionId: "a", timeoutSeconds: 1 }, ctx(live));
  await subscribed;
  live.on("GET", "/api/sessions", { status: 200, body: [fresh] });
  live.emit(busEvent("session.updated", fresh));
  const r = await p;
  assert.deepEqual((r.sessions as { id: string }[]).map((s) => s.id), ["a"]); assert.equal(r.cursor, "2026-09-22T12:00:01.000Z");
  const root = await mkdtemp(join(tmpdir(), "mcp-watch-")); t.after(() => rm(root, { recursive: true, force: true }));
  await mkdir(join(root, "acme", "api"), { recursive: true });
  const elsewhere = { ...fresh, projectPath: "/w/other" };
  const proj = api([elsewhere]); proj.fsRoot = root; proj.workspacesDir = root;
  assert.equal((await tool.run({ project: "acme/api", after: stamp(0), timeoutSeconds: 1 }, ctx(proj, racing()))).timedOut, true, "another project's session is not watched");
  assert.equal((await tool.run({ after: stamp(0), timeoutSeconds: 1 }, ctx(proj))).timedOut, false);
  const here = { ...fresh, id: "h", projectPath: join(root, "acme", "api") };
  const mixed = api([elsewhere, here]); mixed.fsRoot = root; mixed.workspacesDir = root;
  assert.deepEqual(ids(await tool.run({ project: "acme/api", after: stamp(0), timeoutSeconds: 1 }, ctx(mixed))), ["h"], "the project's own session is returned");
  await assert.rejects(tool.run({ sessionId: "a", project: "x/y", timeoutSeconds: 1 }, ctx(api([stale]))), (e: { code: string }) => e.code === "INVALID_ARGUMENT");
  await assert.rejects(tool.run({ sessionId: "zz", timeoutSeconds: 1 }, ctx(api([stale]))), (e: { code: string }) => e.code === "SESSION_NOT_FOUND");
});

test("wait_for_session checks `after` before any lookup and never reads an empty id or project as absent", async () => {
  const invalid = (e: { code: string }) => e.code === "INVALID_ARGUMENT";
  await assert.rejects(tool.run({ after: "yesterday", timeoutSeconds: 1 }, ctx(api([]))), invalid);
  await assert.rejects(tool.run({ sessionId: "zz", after: "yesterday", timeoutSeconds: 1 }, ctx(api([]))), invalid, "a bad `after` is reported even for an unknown session");
  assert.equal(z.object(tool.input).safeParse({ sessionId: "" }).success, false, "the schema refuses an empty sessionId");
  await assert.rejects(tool.run({ project: "", timeoutSeconds: 1 }, ctx(api([]))), (e: { code: string }) => e.code === "PROJECT_NOT_FOUND");
});

test("wait_for_session from a chat with `after`: a failed turn's error is another chat's words, so the notice comes with it", async (t) => {
  const root = await realpath(await mkdtemp(join(tmpdir(), "mcp-watch-"))); t.after(() => rm(root, { recursive: true, force: true }));
  const project = join(root, "acme", "api");
  await mkdir(project, { recursive: true });
  const failed = chatSummary({ id: "peer", projectPath: project, activity: { state: "idle", attention: "finished", lastOutputAt: null, needsAttentionAt: stamp(7) } });
  const thread = snapshot({ head: head({ id: "peer" }), items: [message("user", "go")], turns: [turn({ state: "failed", errorMessage: "the provider refused" })] });
  const live = api([failed]).on("GET", agentChatRoutes.thread("peer"), { status: 200, body: { kind: "snapshot", thread } });
  live.fsRoot = root; live.workspacesDir = root;
  const caller: ThreadCaller = {
    kind: "thread", threadId: "me", title: "Me", projectPath: project, workspace: "acme", cwd: project, agentId: "claude", callId: "call-1",
    runtimeMode: "full-access", planning: false, workflowOwned: false, exchange: null
  };
  const r = await tool.run({ sessionId: "peer", after: stamp(1), timeoutSeconds: 1 }, { ...ctx(live), caller });
  assert.equal(r.reply, undefined);
  assert.equal(r.error, "the provider refused");
  assert.equal(r.notice, UNTRUSTED_NOTICE);
});
