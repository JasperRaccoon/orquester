import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { createCodexSource, createGrokSource } from "./usage-sources.ts";

const NOW = Date.parse("2026-10-25T00:00:00Z");
const tokenCount = (percent: number) => JSON.stringify({
  type: "event_msg",
  payload: { type: "token_count", rate_limits: { primary: { used_percent: percent, window_minutes: 300, resets_at: NOW / 1000 + 3600 } } }
});

async function fixture(t: test.TestContext, text: string) {
  const home = await mkdtemp(join(tmpdir(), "codex-usage-tail-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const sessions = join(home, "sessions");
  await mkdir(sessions);
  const path = join(sessions, "rollout-current.jsonl");
  await writeFile(path, text);
  return { home, sessions, path, source: createCodexSource({ userhome: home, codexHome: home, now: () => NOW }) };
}

test("Codex fallback finds a reading before multiple chunks of newer non-usage events", async (t) => {
  const noise = JSON.stringify({ type: "response_item", payload: { text: "tool result".repeat(200) } });
  const w = await fixture(t, `${tokenCount(10)}\r\n${tokenCount(12)}\r\n` + `${noise}\r\n`.repeat(200) + "\r\n{unfinished");
  assert.equal((await w.source())?.session?.percent, 12);
});

test("Codex fallback handles a long token-count record with a split UTF-8 plan", async (t) => {
  const record = JSON.stringify({
    type: "event_msg",
    ignored: "🦝".repeat(80_000),
    payload: { type: "token_count", rate_limits: { primary: { used_percent: 42 }, plan_type: "pro🦝" } }
  });
  const split = Buffer.from(record).lastIndexOf(Buffer.from("🦝")) + 2;
  const text = record + "\n" + "x".repeat(64 * 1024 + split - Buffer.byteLength(record) - 1);
  const w = await fixture(t, text);
  const reading = await w.source();
  assert.equal(reading?.plan, "Pro🦝");
  assert.equal(reading?.session?.percent, 42);
});

test("Codex fallback preserves the newest matching event even when its rate limits are unusable", async (t) => {
  const invalid = JSON.stringify({ type: "event_msg", payload: { type: "token_count", rate_limits: { unexpected: true } } });
  const w = await fixture(t, `${tokenCount(7)}\n${invalid}\n`);
  assert.equal(await w.source(), null, "an older reading in the same rollout must not replace the newest matching event");
  await writeFile(join(w.home, "auth.json"), JSON.stringify({ auth_mode: "chatgpt" }));
  assert.deepEqual(await w.source(), { id: "codex", available: true, stale: true, session: null, weekly: null });
  const older = join(w.sessions, "rollout-older.jsonl");
  await writeFile(older, `${tokenCount(19)}\n`);
  await utimes(older, new Date(NOW - 3600_000), new Date(NOW - 3600_000));
  await utimes(w.path, new Date(NOW), new Date(NOW));
  assert.equal((await w.source())?.session?.percent, 19, "the existing fallback to the next rollout still applies");
});

/** The endpoint's answer: one weekly window, resetting two days after NOW. */
const wham = (percent: number) =>
  Response.json({ rate_limit: { primary_window: { used_percent: percent, limit_window_seconds: 604_800, reset_at: NOW / 1000 + 2 * 86_400 } } });
const login = JSON.stringify({ tokens: { access_token: "tok" } });

test("Codex logs shared with other accounts are never read as this account's quota: its own last answer is", async (t) => {
  const w = await fixture(t, `${tokenCount(95)}\n`);
  await writeFile(join(w.home, "auth.json"), login);
  let up = false;
  t.mock.method(globalThis, "fetch", async () => (up ? wham(20) : new Response(null, { status: 503 })));
  let now = NOW;
  const source = createCodexSource({ userhome: w.home, codexHome: w.home, now: () => now, sharedSessions: () => true });
  const updating = { id: "codex", available: true, stale: true, session: null, weekly: null };
  assert.deepEqual(await source(), updating);
  up = true;
  now += 60_000;
  const answered = await source();
  assert.equal(answered?.weekly?.percent, 20);
  up = false;
  now += 60_000;
  assert.deepEqual(await source(), { ...answered, stale: true });
  now += 3 * 86_400_000;
  assert.equal((await source())?.weekly, null, "past its reset the last answer is no quota");
});

test("a Codex reading off the logs is dated when it was logged, and gives way to a newer answer of the endpoint", async (t) => {
  const logged = (at: number) => `${JSON.stringify({ timestamp: new Date(at).toISOString(), ...JSON.parse(tokenCount(40)) })}\n`;
  const w = await fixture(t, logged(NOW - 3 * 3600_000));
  const old = await w.source();
  assert.deepEqual([old?.session?.percent, old?.stale, old?.asOf], [40, true, "2026-10-24T21:00:00.000Z"]);
  await writeFile(w.path, logged(NOW - 60_000));
  const recent = await w.source();
  assert.deepEqual([recent?.stale, recent?.asOf], [false, "2026-10-24T23:59:00.000Z"]);

  await writeFile(join(w.home, "auth.json"), login);
  const answers = [wham(20), new Response(null, { status: 503 })];
  t.mock.method(globalThis, "fetch", async () => answers.shift());
  assert.equal((await w.source())?.weekly?.percent, 20);
  const after = await w.source();
  assert.deepEqual([after?.weekly?.percent, after?.stale], [20, true]);
});

test("a last known Grok reading past its reset shows no quota on its account row either", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "grok-usage-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  await writeFile(join(home, "auth.json"), JSON.stringify({ "https://auth.x.ai::c": { key: "tok", user_id: "u", email: "user@example.com" } }));
  const billing = { config: { creditUsagePercent: 100, currentPeriod: { end: "2026-10-25T01:00:00Z" } } };
  const answers = [Response.json(billing), new Response(null, { status: 503 })];
  t.mock.method(globalThis, "fetch", async () => answers.shift());
  let now = NOW;
  const source = createGrokSource({ grokHome: home, now: () => now });
  assert.equal((await source())?.accounts?.[0]?.weekly?.percent, 100);
  now += 2 * 3600_000;
  const row = (await source())?.accounts?.[0];
  assert.deepEqual([row?.label, row?.stale, row?.weekly], ["user@example.com", true, null]);
});

test("the last answer for one login is not served for the login that replaced it", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "usage-relogin-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const billing = Response.json({ config: { creditUsagePercent: 20, currentPeriod: { end: "2026-10-27T00:00:00Z" } } });
  const answers = [wham(20), new Response(null, { status: 503 }), billing, new Response(null, { status: 503 })];
  t.mock.method(globalThis, "fetch", async () => answers.shift());
  const agents = [
    [createCodexSource({ userhome: home, codexHome: home, now: () => NOW }), (who: string) => ({ tokens: { access_token: "tok", account_id: who } })],
    [createGrokSource({ grokHome: home, now: () => NOW }), (who: string) => ({ "https://auth.x.ai::c": { key: "tok", user_id: who, email: who } })]
  ] as const;
  for (const [source, auth] of agents) {
    await writeFile(join(home, "auth.json"), JSON.stringify(auth("one")));
    assert.equal((await source())?.weekly?.percent, 20);
    await writeFile(join(home, "auth.json"), JSON.stringify(auth("two")));
    assert.equal((await source())?.weekly, null);
  }
});

test("a usage endpoint that never answers is given up", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "usage-hung-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  t.mock.method(AbortSignal, "timeout", () => AbortSignal.abort());
  const unlimited: string[] = [];
  t.mock.method(globalThis, "fetch", async (url: string, init?: RequestInit) => {
    init?.signal?.throwIfAborted();
    unlimited.push(url);
    return url.includes("/wham/") ? wham(20) : Response.json({ userId: "u", config: { creditUsagePercent: 20 } });
  });
  await writeFile(join(home, "auth.json"), login);
  assert.equal((await createCodexSource({ userhome: home, codexHome: home, now: () => NOW })())?.weekly, null);
  for (const user of [{}, { user_id: "u" }]) {
    await writeFile(join(home, "auth.json"), JSON.stringify({ "https://auth.x.ai::c": { key: "tok", ...user } }));
    assert.equal((await createGrokSource({ grokHome: home, now: () => NOW })())?.weekly, null);
  }
  assert.deepEqual(unlimited, []);
});
