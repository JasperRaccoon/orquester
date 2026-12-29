/**
 * Agent pushes: `notify_user`'s payload and rate limits (a fake clock),
 * the approval-card push, and `POST /api/push/notify` keyed on the request's principal — never on its body.
 */
import { test, type TestContext } from "node:test";
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, rmdir, writeFile } from "node:fs/promises";
import { Agent } from "node:https";
import type { LookupFunction } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import Fastify from "fastify";
import webpush from "web-push";
import type { PushNotificationEvent, SessionSummary } from "@orquester/api";
import type { CallerPrincipal } from "@orquester/api/agent-chat";
import { Broadcaster } from "./broadcaster.ts";
import { InjectDaemonApi, withPrincipal } from "./mcp/daemon-api.ts";
import { chatSummary } from "./mcp/fixtures.ts";
import { registerPrincipalHook } from "./mcp/principal.ts";
import { testServer } from "./server-testing.ts";
import { AGENT_PUSH_CREDENTIAL_INTERVAL_MS, AGENT_PUSH_THREAD_INTERVAL_MS, PushService, SIGN_IN_ALERT_INTERVAL_MS, isValidPushEndpoint, pushRateKey, registerPushNotifyRoute } from "./push.ts";

/** A PushService over a temp push.json with one subscription, a fake clock, and every payload it sends. */
async function rig(t: TestContext, onNotification?: (event: PushNotificationEvent) => void) {
  const dir = await mkdtemp(join(tmpdir(), "orq-push-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const sent: Record<string, unknown>[] = [];
  t.mock.method(webpush, "sendNotification", async (sub: { endpoint: string }, payload: string, options: { agent?: unknown }) => {
    assert.ok(options.agent instanceof Agent, "the connection is pinned to the checked addresses");
    const { lookup } = options.agent.options as { lookup?: LookupFunction };
    lookup!(new URL(sub.endpoint).hostname, {}, (_error, address) => assert.equal(address, "8.8.8.8"));
    sent.push(JSON.parse(payload) as Record<string, unknown>);
    return { statusCode: 201, body: "", headers: {} };
  });
  const clock = { now: Date.parse("2026-10-15T12:00:00.000Z") };
  const errors: unknown[][] = [];
  /** What each host of a push resolves to: an address of a push service, unless a test names another. */
  const addresses = new Map<string, string>();
  const push = new PushService(join(dir, "push.json"), { error: (...args: unknown[]) => errors.push(args) }, {
    now: () => clock.now,
    onNotification,
    lookup: async (hostname) => {
      const address = addresses.get(hostname) ?? "8.8.8.8";
      return [{ address, family: address.includes(":") ? 6 : 4 }];
    }
  });
  await push.subscribe({ endpoint: "https://push.example.com/device-1", keys: { p256dh: "p", auth: "a" } });
  return { push, sent, clock, errors, addresses };
}

const thread = (threadId: string) => pushRateKey({ kind: "agent", threadId, projectPath: "/w/acme/api" });

test("notify_user's push: flattened, capped text, deep-linked to the chat, and never an action button", async (t) => {
  const { push, sent } = await rig(t);
  const r = await push.notifyAgent({ title: "Build\nfinished ‮evil\u0007", body: "All 412 tests pass.\nReady for review.", sessionId: "c1" }, thread("c1"));
  assert.deepEqual(r, { ok: true, sent: 1 });
  assert.deepEqual(sent, [{ title: "Build finished evil", body: "All 412 tests pass.\nReady for review.", tag: "session-c1", sessionId: "c1" }]);
  assert.equal("actions" in sent[0]!, false);
  // An external client's push names no chat: a generic tag, no deep link.
  await push.notifyAgent({ title: "x".repeat(500) }, null);
  assert.deepEqual({ ...sent[1], title: (sent[1]!.title as string).length }, { title: 120, body: "", tag: "orquester-agent", sessionId: "" });
});

test("rate limits: one push per chat per 5 minutes, one per external credential per minute, none for a person; every accepted call takes its slot", async (t) => {
  const { push, sent, clock } = await rig(t);
  assert.equal((await push.notifyAgent({ title: "a" }, thread("c1"))).ok, true);
  const refused = await push.notifyAgent({ title: "b" }, thread("c1"));
  assert.deepEqual(refused, { ok: false, retryAfterMs: AGENT_PUSH_THREAD_INTERVAL_MS });
  assert.equal((await push.notifyAgent({ title: "other chat" }, thread("c2"))).ok, true, "chats are limited separately");
  clock.now += AGENT_PUSH_THREAD_INTERVAL_MS - 1;
  assert.deepEqual(await push.notifyAgent({ title: "c" }, thread("c1")), { ok: false, retryAfterMs: 1 });
  clock.now += 1;
  assert.equal((await push.notifyAgent({ title: "d" }, thread("c1"))).ok, true);

  const credential = pushRateKey({ kind: "external", credentialId: "cred_1" });
  assert.deepEqual(credential, { key: "credential:cred_1", intervalMs: AGENT_PUSH_CREDENTIAL_INTERVAL_MS });
  assert.equal((await push.notifyAgent({ title: "e" }, credential)).ok, true);
  assert.equal((await push.notifyAgent({ title: "f" }, credential)).ok, false);
  clock.now += AGENT_PUSH_CREDENTIAL_INTERVAL_MS;
  assert.equal((await push.notifyAgent({ title: "g" }, credential)).ok, true);

  assert.equal(pushRateKey({ kind: "user" }), null);
  for (const title of ["h", "i", "j"]) assert.equal((await push.notifyAgent({ title }, null)).ok, true, "a person's own pushes are not limited");
  assert.deepEqual(sent.map((p) => p.title), ["a", "other chat", "d", "e", "g", "h", "i", "j"]);
});

test("a rate-limited slot is taken even when nobody is subscribed, so the limit cannot be probed around", async (t) => {
  const { push, sent } = await rig(t);
  await push.unsubscribe("https://push.example.com/device-1");
  assert.deepEqual(await push.notifyAgent({ title: "a" }, thread("c1")), { ok: true, sent: 0 });
  assert.equal((await push.notifyAgent({ title: "b" }, thread("c1"))).ok, false);
  assert.deepEqual(sent, []);
});

test("an approval card pushes \"Approval needed: <title>\" for its chat, with no action button, debounced per chat", async (t) => {
  const { push, sent, clock } = await rig(t);
  const session = chatSummary({ id: "c7", title: "Implement auth", projectPath: "/w/acme/api" }) as SessionSummary;
  await push.notifyApprovalNeeded(session, "Claude wants to create the workflow \"Nightly\"");
  assert.deepEqual(sent, [{ title: "Approval needed: Claude wants to create the workflow \"Nightly\"", body: "Implement auth in api", tag: "session-c7", sessionId: "c7" }]);
  await push.notifyApprovalNeeded(session, "Another card");
  assert.equal(sent.length, 1, "a second card within the debounce window does not push again");
  clock.now += 30_000;
  await push.notifyApprovalNeeded(session, "x".repeat(400));
  assert.equal((sent[1]!.title as string).length, 120);
  assert.ok(sent.every((payload) => !("actions" in payload)));
});

test("POST /api/push/notify: validated body, the agent's push always deep-links to its own chat, 429 RATE_LIMITED past the limit", async (t) => {
  const { push, sent } = await rig(t);
  const app = Fastify();
  t.after(() => app.close());
  registerPrincipalHook(app);
  registerPushNotifyRoute(app, push);
  const api = new InjectDaemonApi({ app, authorization: undefined, agentChat: null, broadcaster: new Broadcaster(), fsRoot: "/w", workspacesDir: "/w" });
  const agent: CallerPrincipal = { kind: "agent", threadId: "c1", projectPath: "/w/acme/api" };
  const asAgent = withPrincipal(api, agent);

  for (const body of [{}, { title: "  " }, { title: "x".repeat(121) }, { title: "ok", body: "y".repeat(301) }, { title: "ok", body: 7 }, { title: "ok", sessionId: 7 }]) {
    const res = await asAgent.request("POST", "/api/push/notify", { body });
    assert.equal(res.status, 400, JSON.stringify(body));
    assert.equal((res.body as { code: string }).code, "INVALID_ARGUMENT");
  }
  // A title with nothing visible once flattened is refused like an empty one.
  assert.equal((await asAgent.request("POST", "/api/push/notify", { body: { title: "\u202e\u200b\u0007" } })).status, 400);
  // A refused body takes no slot.
  const first = await asAgent.request("POST", "/api/push/notify", { body: { title: "Done", body: "PR is up", sessionId: "someone-else" } });
  assert.deepEqual(first, { status: 200, body: { sent: 1 } });
  assert.deepEqual(sent[0], { title: "Done", body: "PR is up", tag: "session-c1", sessionId: "c1" });
  const again = await asAgent.request("POST", "/api/push/notify", { body: { title: "Again" } });
  assert.equal(again.status, 429);
  assert.equal((again.body as { code: string }).code, "RATE_LIMITED");
  assert.equal((again.body as { retryAfterSeconds: number }).retryAfterSeconds, 300);
  // The user (no principal token) is not limited and may name a chat to open.
  const user = await api.request("POST", "/api/push/notify", { body: { title: "From me", sessionId: "c9" } });
  assert.equal(user.status, 200);
  assert.deepEqual(sent.at(-1), { title: "From me", body: "", tag: "session-c9", sessionId: "c9" });
  // An external credential is limited per credential.
  const external = withPrincipal(api, { kind: "external", credentialId: "cred_x" });
  assert.equal((await external.request("POST", "/api/push/notify", { body: { title: "1" } })).status, 200);
  assert.equal((await external.request("POST", "/api/push/notify", { body: { title: "2" } })).status, 429);
});

test("every push past its debounce or limit reaches the observer with its kind and deep link, subscribers or not; a test push does not", async (t) => {
  const seen: PushNotificationEvent[] = [];
  const { push, sent } = await rig(t, (event) => seen.push(event));
  const session = chatSummary({ id: "c7", title: "Implement auth", projectPath: "/w/acme/api" }) as SessionSummary;
  await push.notifyStructural(session, "finished");
  await push.notifyStructural(session, "finished");
  await push.notifyStructural(session, "plan-ready");
  await push.notifyAttention(session);
  await push.notifyApprovalNeeded(session, "Run the migration");
  await push.notifyAgent({ title: "Deployed", body: "v2 is live", sessionId: "c7" }, thread("c7"));
  await push.notifyAgent({ title: "Refused" }, thread("c7"));
  await push.notifyAgent({ title: "From a script" }, null);
  await push.notifyWorkflowRun({ title: "Workflow failed: Nightly", body: "A block failed.", tag: "workflow-w1", workflowId: "w1", runId: "r1" });
  await push.sendTest();
  assert.deepEqual(seen, [
    { kind: "finished", title: "Implement auth in api finished", body: "", tag: "session-c7", sessionId: "c7" },
    { kind: "plan-ready", title: "Implement auth in api has a plan ready", body: "", tag: "session-c7", sessionId: "c7" },
    { kind: "attention", title: "Implement auth in api needs your attention", body: "", tag: "session-c7", sessionId: "c7" },
    { kind: "approval", title: "Approval needed: Run the migration", body: "Implement auth in api", tag: "session-c7", sessionId: "c7" },
    { kind: "agent", title: "Deployed", body: "v2 is live", tag: "session-c7", sessionId: "c7" },
    { kind: "agent", title: "From a script", body: "", tag: "orquester-agent" },
    { kind: "workflow", title: "Workflow failed: Nightly", body: "A block failed.", tag: "workflow-w1", workflowId: "w1", runId: "r1" }
  ]);
  // The Web Push payloads are unchanged: no kind, and `sessionId` always present.
  assert.deepEqual(sent.at(-2), { title: "Workflow failed: Nightly", body: "A block failed.", tag: "workflow-w1", workflowId: "w1", runId: "r1", sessionId: "" });
  assert.deepEqual(sent[5], { title: "From a script", body: "", tag: "orquester-agent", sessionId: "" });
  assert.ok(sent.every((payload) => !("kind" in payload)));

  // Nobody subscribed: the observer still hears it.
  await push.unsubscribe("https://push.example.com/device-1");
  await push.notifyStructural(chatSummary({ id: "c8", title: "Docs", projectPath: "" }) as SessionSummary, "needs-input");
  assert.deepEqual(seen.at(-1), { kind: "needs-input", title: "Docs needs your input", body: "", tag: "session-c8", sessionId: "c8" });
});

test("an observer that throws is logged and never stops the push", async (t) => {
  const { push, sent, errors } = await rig(t, () => {
    throw new Error("bus down");
  });
  await push.notifyStructural(chatSummary({ id: "c9" }) as SessionSummary, "finished");
  assert.equal(sent.length, 1);
  assert.equal(errors.length, 1);
});

test("a workflow gate's push carries the gate for its deep link (kind workflow)", async (t) => {
  const seen: PushNotificationEvent[] = [];
  const { push, sent } = await rig(t, (event) => seen.push(event));
  await push.notifyWorkflowGate({ title: "Needs you: Deploy", body: "Ship?", tag: "workflow-gate-r1-g1", workflowId: "w1", runId: "r1", gateId: "g1" });
  assert.deepEqual(seen, [{ kind: "workflow", title: "Needs you: Deploy", body: "Ship?", tag: "workflow-gate-r1-g1", workflowId: "w1", runId: "r1", gateId: "g1" }]);
  assert.deepEqual(sent.at(-1), { title: "Needs you: Deploy", body: "Ship?", tag: "workflow-gate-r1-g1", workflowId: "w1", runId: "r1", gateId: "g1", sessionId: "" });
});

test("sign-in alerts push at most once per 15 minutes and open no chat", async (t) => {
  const { push, sent, clock } = await rig(t);
  await push.notifySignInAlert("Someone entered your Orquester password from 203.0.113.1 but not a valid code.");
  await push.notifySignInAlert("Sign-in with a code is locked.");
  assert.deepEqual(sent, [{ title: "Orquester sign-in alert", body: "Someone entered your Orquester password from 203.0.113.1 but not a valid code.", tag: "orquester-sign-in", sessionId: "" }]);
  clock.now += SIGN_IN_ALERT_INTERVAL_MS;
  await push.notifySignInAlert("Sign-in with a code is locked.");
  assert.equal(sent.length, 2);
});

const VAPID = { publicKey: "public", privateKey: "private", subject: "mailto:a@example.com" };
const device = (name: string) => ({ endpoint: `https://push.example.com/${name}`, keys: { p256dh: "p", auth: "a" }, createdAt: "2026-10-15T12:00:00.000Z" });

test("a subscription in push.json that does not read is dropped alone; a corrupt push.json is moved aside, never written over", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-push-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const file = join(dir, "push.json");
  const errors: unknown[][] = [];
  const logger = { error: (...args: unknown[]) => errors.push(args) };

  await writeFile(file, JSON.stringify({ version: 1, vapid: VAPID, subscriptions: [{ ...device("bad"), keys: { p256dh: 7, auth: "a" } }, device("good")] }));
  assert.deepEqual(await new PushService(file, logger).info(), { supported: true, vapidPublicKey: "public", subscriptionCount: 1 });
  assert.equal(errors.length, 0);

  const corrupt = '{"version":1,"vapid":{"privateKey":"private"';
  await writeFile(file, corrupt);
  const { vapidPublicKey } = await new PushService(file, logger).info();
  assert.equal(JSON.parse(await readFile(file, "utf8")).vapid.publicKey, vapidPublicKey);
  const aside = (await readdir(dir)).filter((name) => name.startsWith("push.json.corrupt-"));
  assert.equal(aside.length, 1);
  assert.equal(await readFile(join(dir, aside[0]!), "utf8"), corrupt);
  assert.equal(errors.length, 1);
  assert.equal(JSON.stringify(errors).includes("private"), false, "the log does not quote the file");
});

test("a push.json that cannot be read fails the call and is read again at the next one", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-push-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const file = join(dir, "push.json");
  await mkdir(file);
  const push = new PushService(file, { error() {} });
  await assert.rejects(push.info(), { code: "EISDIR" });
  await rmdir(file);
  await writeFile(file, JSON.stringify({ version: 1, vapid: VAPID, subscriptions: [device("one")] }));
  assert.deepEqual(await push.info(), { supported: true, vapidPublicKey: "public", subscriptionCount: 1 });
});

test("devices that subscribe at the same moment are all saved", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-push-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const file = join(dir, "push.json");
  const push = new PushService(file);
  await Promise.all(Array.from({ length: 8 }, (_, i) => push.subscribe(device(`device-${i}`))));
  assert.equal((await new PushService(file).info()).subscriptionCount, 8);
});

test("a push is not sent to a host that resolves to a non-public address, whatever its name; the other devices get it", async (t) => {
  const { push, sent, errors, addresses } = await rig(t);
  for (const [host, address] of [["rebind.example.com", "127.0.0.1"], ["ula.example.com", "fd00::1"]] as const) {
    addresses.set(host, address);
    await push.subscribe({ endpoint: `https://${host}/x`, keys: { p256dh: "p", auth: "a" } });
  }
  assert.deepEqual(await push.notifyAgent({ title: "a" }, null), { ok: true, sent: 1 });
  assert.equal(sent.length, 1);
  assert.deepEqual(errors.map(([, error]) => (error as Error).message), ["rebind.example.com resolves to a non-public address", "ula.example.com resolves to a non-public address"]);
  assert.equal((await push.info()).subscriptionCount, 3);
});

test("a push service that never answers is given up on; the other devices get the push", async (t) => {
  const { push, errors } = await rig(t);
  await push.subscribe({ endpoint: "https://silent.example.com/x", keys: { p256dh: "p", auth: "a" } });
  const deadline = new AbortController();
  t.mock.method(AbortSignal, "timeout", () => deadline.signal);
  t.mock.method(webpush, "sendNotification", (sub: { endpoint: string }) => {
    if (!sub.endpoint.includes("silent")) return Promise.resolve({ statusCode: 201, body: "", headers: {} });
    setImmediate(() => deadline.abort());
    return new Promise(() => {});
  });
  assert.deepEqual(await push.notifyAgent({ title: "a" }, null), { ok: true, sent: 1 });
  assert.deepEqual(errors.map(([, error]) => (error as Error).message), ["silent.example.com did not answer in time"]);
});

test("a push endpoint is a public https URL, whatever the spelling of a local name", () => {
  assert.equal(isValidPushEndpoint("https://fcm.googleapis.com/fcm/send/x"), true);
  for (const host of ["localhost:8443", "localhost.:8443", "foo.localhost", "Foo.Localhost.", "printer.local.", "metadata.google.internal.", "127.0.0.1", "[::1]"]) {
    assert.equal(isValidPushEndpoint(`https://${host}/x`), false, host);
  }
  assert.equal(isValidPushEndpoint("http://push.example.com/x"), false);
});

test("a push subscription needs keys that are text and a public endpoint", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-push-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const push = new PushService(join(dir, "push.json"));
  const app = testServer(dir, { push }, "local");
  t.after(() => app.close());
  const subscribe = (payload: object) => app.inject({ method: "POST", url: "/api/push/subscriptions", payload });
  const { endpoint, keys } = device("one");

  for (const payload of [{ endpoint }, { endpoint, keys: { p256dh: "p", auth: "" } }, { endpoint, keys: { p256dh: 7, auth: "a" } }]) {
    const refused = await subscribe(payload);
    assert.deepEqual([refused.statusCode, refused.json()], [400, { code: "INVALID_REQUEST", message: "endpoint and keys required." }]);
  }
  const inside = await subscribe({ endpoint: "https://127.0.0.1/one", keys });
  assert.deepEqual([inside.statusCode, inside.json()], [400, { code: "INVALID_REQUEST", message: "endpoint must be a public https URL." }]);
  assert.equal((await subscribe({ endpoint, keys })).statusCode, 204);
  assert.equal((await push.info()).subscriptionCount, 1);
});
