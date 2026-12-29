// The failover matrix: a usage limit or an auth failure never fails the block while
// an eligible candidate remains in its chain.

import assert from "node:assert/strict";
import test from "node:test";
import type { AgentChainEntry, AgentHop, UsageResponse } from "@orquester/api";
import type { AgentBlockOutput } from "./executor.ts";
import { candidateKey, coolDown, emptyMemory, type FailoverDeps } from "./failover.ts";
import { FakeClock } from "./testing/fake-clock.ts";
import { MemoryCooldowns, staticAccounts, staticUsage } from "./testing/fake-context.ts";
import { DEFAULT_FAKE_AGENTS, FakeChatHost, type FakeAgent } from "./testing/fake-chat-host.ts";
import { byAccount, type ProviderStep } from "./testing/fake-chat-host.ts";
import { account, agentNode, testWorkflow } from "./testing/fake-context.ts";
import { errorOf, outputOf, Scenario } from "./testing/scenario.ts";

const CLAUDE = [account("claude", "a1", "alpha"), account("claude", "a2", "beta"), account("claude", "a3", "gamma")];
const CODEX = [account("codex", "c1", "cx-one"), account("codex", "c2", "cx-two")];
const FIXED = { strategy: "fixed", includeSystem: false, soonestResetWindow: "weekly", leastUsedMetric: "max", unknownUsage: "last" } as const;
const HOUR = 60 * 60_000;

function chain(...entries: [string, string, string[]?][]): AgentChainEntry[] {
  return entries.map(([agent, model, accounts]) => ({ agent, model, accounts: { ...FIXED, ...(accounts ? { accounts } : {}) } }));
}

const ok = (text = "finished"): ProviderStep[] => [{ kind: "say", text }];
const limitAt = (sc: Scenario, inMs = HOUR) => new Date(sc.clock.now().getTime() + inMs).toISOString();

/** The same-family switch of step 3: interrupt, idle, `/account`, the continue message — the session kept. */
function assertSwitched(sc: Scenario, out: AgentBlockOutput, accounts: string[]): void {
  assert.equal(sc.host.sessions.size, 1, "the session is kept");
  assert.deepEqual(out.hops.map((h) => h.accountId), accounts);
  assert.deepEqual(out.hops.map((h) => h.via), ["initial", ...accounts.slice(1).map(() => "switched")]);
  const session = sc.host.session(out.sessionId);
  const switches = session.commands.filter((c) => c.name === "account" && !c.deduped).map((c) => c.body.accountId);
  assert.deepEqual(switches, accounts.slice(1));
  for (const hop of out.hops.slice(0, -1)) assert.equal(hop.reason, "usage_limit");
}

test("limit at create (the provider never starts): switch account in the same session", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ a1: [{ kind: "limit", atStart: true }], a2: ok("done on beta") }) });
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(out.text, "done on beta");
  assert.equal(out.accountId, "a2");
  assertSwitched(sc, out, ["a1", "a2"]);
});

test("limit mid-turn: the partial work stays in the session and the new account continues it", async () => {
  const sc = new Scenario({
    accounts: CLAUDE,
    behaviour: byAccount({ a1: [{ kind: "say", text: "half done" }, { kind: "wait", ms: 30_000 }, { kind: "limit" }], a2: ok("rest done") })
  });
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(out.text, "rest done");
  assertSwitched(sc, out, ["a1", "a2"]);
});

test("limit while parked (Claude's warning, turn still running): cooled until resetsAt, interrupted, switched", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: () => [] });
  const resetsAt = limitAt(sc, 3 * HOUR);
  sc.host.behaviour = byAccount({ a1: [{ kind: "say", text: "working" }, { kind: "limit", parked: true, resetsAt }], a2: ok() });
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assertSwitched(sc, out, ["a1", "a2"]);
  assert.equal(out.hops[0]!.resetsAt, resetsAt);
  assert.equal(sc.cooldowns.entries["claude:a1"]!.until, resetsAt);
  assert.equal(sc.cooldowns.entries["claude:a1"]!.reason, "usage_limit");
  const first = sc.host.session(out.sessionId).turns[0]!;
  assert.equal(first.state, "interrupted", "the parked turn was interrupted");
});

test("limit during background work: the whole thread is interrupted, then switched", async () => {
  const sc = new Scenario({
    accounts: CLAUDE,
    behaviour: byAccount({
      a1: [{ kind: "say", text: "spawned helpers" }, { kind: "background", steps: [{ kind: "wait", ms: 40_000 }, { kind: "limit" }] }],
      a2: ok("helpers redone")
    })
  });
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(out.text, "helpers redone");
  assertSwitched(sc, out, ["a1", "a2"]);
  const interrupts = sc.host.session(out.sessionId).commands.filter((c) => c.name === "interrupt");
  assert.ok(interrupts.every((c) => !("turnId" in c.body)), "the interrupt never names a turn");
});

test("a switch refused once (something still in flight) waits for idle again, then switches", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ a1: [{ kind: "limit" }], a2: ok() }) });
  sc.host.refuseAccountSwitches = 1;
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(sc.host.sessions.size, 1);
  assert.equal(out.accountId, "a2");
});

test("a switch the host keeps refusing hands off to a NEW session on the same agent's next account", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ a1: [{ kind: "say", text: "partial" }, { kind: "limit" }], a2: ok("new session done") }) });
  sc.host.refuseAccountSwitches = 10;
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(out.text, "new session done");
  assert.equal(sc.host.sessions.size, 2);
  assert.deepEqual(out.hops.map((h) => [h.accountId, h.via]), [["a1", "initial"], ["a2", "handoff"]]);
});

test("cross-family handoff: a new session with the handoff prompt (original prompt, notice, last messages, git status)", async () => {
  const sc = new Scenario({
    accounts: [account("claude", "a1", "alpha"), ...CODEX],
    behaviour: byAccount({ a1: [{ kind: "say", text: "I changed src/app.ts" }, { kind: "say", text: "Next: tests" }, { kind: "limit" }], c1: ok("codex finished") })
  });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"], ["codex", "gpt-5"]), prompt: { kind: "text", text: "Fix issue #7." } })]);
  const { result } = await sc.run(wf, "n1", { gitStatus: " M src/app.ts\n?? src/new.ts\n" });
  const out = outputOf(result);
  assert.equal(out.text, "codex finished");
  assert.equal(out.agent, "codex");
  assert.equal(out.accountId, "c1");
  assert.equal(sc.host.sessions.size, 2);
  assert.deepEqual(out.hops.map((h) => [h.agent, h.accountId, h.via]), [["claude", "a1", "initial"], ["codex", "c1", "handoff"]]);
  const handoff = sc.host.turnLog.find((t) => t.refId === "codex")!.input;
  assert.ok(handoff.startsWith("Fix issue #7.\n\n"), "the original prompt first");
  assert.ok(handoff.includes("A previous agent (claude) was cut off by a usage limit."));
  assert.ok(handoff.includes("I changed src/app.ts\n\nNext: tests"), "the previous agent's messages");
  assert.ok(handoff.includes(" M src/app.ts\n?? src/new.ts"), "git status --short");
  const create = sc.host.calls.filter((c) => c.method === "POST" && c.path === "/api/sessions")[1]!.body as Record<string, unknown>;
  assert.deepEqual(create.owner, { kind: "workflow", workflowId: "wf-1", runId: "run-1", nodeId: "n1" }, "the same owner");
  assert.equal(create.accountId, "c1");
});

test("an auth handoff says the login failed and never passes the provider's error text as the agent's messages", async () => {
  const sc = new Scenario({
    accounts: [account("claude", "a1", "alpha"), ...CODEX],
    behaviour: byAccount({
      a1: [{ kind: "say", text: "I changed src/app.ts" }, { kind: "say", text: "Invalid API key · Please run /login" }, { kind: "auth" }],
      c1: ok("codex finished")
    })
  });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"], ["codex", "gpt-5"]), prompt: { kind: "text", text: "Fix issue #7." } })]);
  const out = outputOf((await sc.run(wf, "n1")).result);
  assert.equal(out.agent, "codex");
  const handoff = sc.host.turnLog.find((t) => t.refId === "codex")!.input;
  assert.equal(out.hops[0]?.reason, "auth");
  assert.match(handoff, /login failed/);
  assert.doesNotMatch(handoff, /usage limit/);
  assert.ok(handoff.includes("I changed src/app.ts"), "the real assistant message is kept");
  assert.doesNotMatch(handoff, /Invalid API key/, "the provider's auth error is not a message of the agent");
});

test("the handoff caps the previous messages at 32 KiB (newest kept) and git status at 8 KiB", async () => {
  const big = "x".repeat(40 * 1024);
  const sc = new Scenario({
    accounts: [account("claude", "a1"), ...CODEX],
    behaviour: byAccount({ a1: [{ kind: "say", text: `old ${big}` }, { kind: "say", text: "NEWEST" }, { kind: "limit" }], c1: ok() })
  });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"], ["codex", "gpt-5"]) })]);
  await sc.run(wf, "n1", { gitStatus: `${"M f\n".repeat(4 * 1024)}` });
  const handoff = sc.host.turnLog.find((t) => t.refId === "codex")!.input;
  assert.ok(handoff.includes("NEWEST"));
  assert.ok(Buffer.byteLength(handoff) < 32 * 1024 + 8 * 1024 + 2 * 1024);
});

test("the handoff carries less into a small context window: what the window leaves after the prompt (newest kept)", async () => {
  const agents: FakeAgent[] = [
    ...DEFAULT_FAKE_AGENTS.filter((a) => a.id !== "opencode"),
    { id: "opencode", name: "OpenCode", adapter: "opencode", models: [{ slug: "oc/small", name: "Small", isDefault: true, contextWindow: 30_000 }] }
  ];
  const sc = new Scenario({
    agents,
    accounts: [account("claude", "a1")],
    behaviour: byAccount({ a1: [{ kind: "say", text: `old ${"x".repeat(20 * 1024)}` }, { kind: "say", text: "NEWEST" }, { kind: "limit" }], opencode: ok() })
  });
  const prompt = "Fix issue #7.";
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"], ["opencode", "oc/small"]), prompt: { kind: "text", text: prompt } })]);
  await sc.run(wf, "n1");
  const handoff = sc.host.turnLog.find((t) => t.refId === "opencode")!.input;
  assert.ok(handoff.startsWith(`${prompt}\n\n`) && handoff.includes("NEWEST"));
  // 30k model window, with its reply reserve, prompt, preamble and git section kept free.
  const budget = 3_747;
  const carried = /The previous agent's last messages \(the oldest part cut\):\n\n([\s\S]*?)\n\n`git status/.exec(handoff)?.[1] ?? "";
  assert.ok(carried.endsWith("NEWEST") && Buffer.byteLength(carried) <= budget, "only the window's share, newest kept");
});

test("OpenCode has no accounts: a limit goes to the next chain entry", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ opencode: [{ kind: "limit" }], a1: ok("claude took over") }) });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["opencode", "oc/model"], ["claude", "opus"]) })]);
  const out = outputOf((await sc.run(wf, "n1")).result);
  assert.equal(out.text, "claude took over");
  assert.equal(sc.host.commandCount("account"), 0, "no account switch on OpenCode");
  assert.ok(sc.cooldowns.entries["opencode:provider:oc"], "the answering provider owns the cooldown");
  assert.equal(sc.cooldowns.entries["opencode:system"], undefined, "other OpenCode providers stay eligible");
  assert.deepEqual(out.hops.map((h) => [h.agent, h.accountId, h.via]), [["opencode", "system", "initial"], ["claude", "a1", "handoff"]]);
});

test("chain exhausted: fails all_burnt with every hop and skip", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1", "alpha"), account("claude", "a2", "beta"), ...CODEX], behaviour: () => [{ kind: "limit" }] });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"], ["codex", "gpt-5"]) })]);
  const { result } = await sc.run(wf, "n1");
  const error = errorOf(result);
  assert.equal(error.kind, "all_burnt");
  const detail = error.detail as { hops: AgentHop[]; skipped: { accountId: string; why: string }[] };
  assert.deepEqual(detail.hops.map((h) => h.accountId), ["a1", "a2", "c1", "c2"]);
  assert.ok(detail.hops.every((h) => h.reason === "usage_limit"));
  assert.deepEqual(new Set(detail.skipped.map((s) => s.accountId)), new Set(["a1", "a2", "c1", "c2"]));
});

test("wait-for-reset: waits until the earliest reset, then resumes in the same session on that account", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1", "alpha")], behaviour: () => [] });
  const resetsAt = limitAt(sc, 2 * HOUR);
  let calls = 0;
  sc.host.behaviour = () => (++calls === 1 ? [{ kind: "limit", resetsAt }] : ok("after the reset"));
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 5 }, maxMinutes: 60 })]);
  const { result, fc } = await sc.run(wf, "n1");
  const out = outputOf(result);
  assert.equal(out.text, "after the reset");
  assert.equal(sc.host.sessions.size, 1);
  assert.deepEqual(out.hops.map((h) => [h.accountId, h.via]), [["a1", "initial"], ["a1", "resumed"]]);
  const resumeTurn = sc.host.session(out.sessionId).commands.filter((c) => c.name === "turn").at(-1)!;
  assert.match(String(resumeTurn.body.input), /reset/, "the resume says the limit reset");
  assert.doesNotMatch(String(resumeTurn.body.input), /another account/, "the account never moved");
  assert.ok(sc.clock.now().getTime() >= Date.parse(resetsAt));
  assert.ok(fc.updates.some((u) => u.waitingUntil === resetsAt), "the block shows what it waits for");
  const waiting = fc.persisted.find((p) => p?.kind === "agent" && p.phase === "waiting-reset");
  assert.ok(waiting, "the wait is persisted");
});

test("a user who moves the chat during a wait for a reset is not moved away again", async () => {
  const sc = new Scenario({ accounts: CLAUDE.slice(0, 2), behaviour: () => [] });
  const limits: ProviderStep[] = [3, 2].map((hours) => ({ kind: "limit", resetsAt: limitAt(sc, hours * HOUR) }));
  sc.host.behaviour = () => {
    const limit = limits.shift();
    return limit ? [limit] : ok("on the user's account");
  };
  sc.clock.setTimeout(() => {
    const { id } = sc.host.sessionsOwnedBy("n1")[0]!;
    void sc.host.request("POST", `/api/sessions/${id}/account`, { body: { commandId: "user-account", accountId: "a1" } });
  }, HOUR);
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 5 } })]);
  const out = outputOf((await sc.run(wf, "n1")).result);
  assert.equal(out.text, "on the user's account");
  assert.deepEqual(out.hops.map((h) => [h.accountId, h.via]), [["a1", "initial"], ["a2", "switched"], ["a1", "switched"]]);
});

test("wait-for-reset refuses a reset beyond maxWaitHours measured from the first wait", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1")], behaviour: () => [] });
  const startedAt = sc.clock.now().getTime();
  let calls = 0;
  sc.host.behaviour = () => (++calls <= 2 ? [{ kind: "limit", resetsAt: limitAt(sc, 3 * HOUR) }] : ok("must not get another wait budget"));
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 5 } })]);
  const error = errorOf((await sc.run(wf, "n1")).result);
  assert.equal(error.kind, "all_burnt");
  assert.equal(calls, 2);
  const elapsed = sc.clock.now().getTime() - startedAt;
  assert.ok(elapsed >= 3 * HOUR && elapsed < 4 * HOUR, `waited ${elapsed / HOUR} h`);
});

test("an auth failure skips the account (1 h cooldown, unusable for the run) and fails over", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ a1: [{ kind: "auth" }], a2: ok() }) });
  const start = sc.clock.now().getTime();
  const out = outputOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(out.accountId, "a2");
  assert.equal(out.hops[0]!.reason, "auth");
  const continued = sc.host.turnLog.at(-1)!.input;
  assert.match(continued, /login failed/);
  assert.doesNotMatch(continued, /usage limit/);
  const cooldown = sc.cooldowns.entries["claude:a1"]!;
  assert.equal(cooldown.reason, "auth");
  assert.equal(Date.parse(cooldown.until), start + HOUR + (Date.parse(cooldown.setAt) - start));
});

test("wait-for-reset never waits for an account whose login was refused: the block fails at once", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1", "alpha")], behaviour: () => [{ kind: "auth" }] });
  const start = sc.clock.now().getTime();
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 5 } })]);
  assert.equal(errorOf((await sc.run(wf, "n1")).result).kind, "all_burnt");
  assert.ok(sc.clock.now().getTime() - start < HOUR);
});

test("an account whose limit was reset early is tried again in the same block, once", async () => {
  const sc = new Scenario({ accounts: CLAUDE.slice(0, 2), behaviour: () => [] });
  const resetsAt = limitAt(sc, 5 * HOUR);
  const row = (id: string, asOf: string) => ({ id, label: id, available: true, stale: false, session: { percent: 3, resetsAt }, weekly: null, asOf });
  // Every limit names a reset 5 h away, while each usage reading (a minute old) says 3 %.
  sc.host.behaviour = () => [{ kind: "wait", ms: 3 * 60_000 }, { kind: "limit", resetsAt }];
  sc.usage.snapshot = () => {
    const asOf = new Date(sc.clock.now().getTime() - 60_000).toISOString();
    return { agents: [{ id: "claude", available: true, stale: false, session: null, weekly: null, asOf, accounts: [row("a1", asOf), row("a2", asOf)] }] };
  };
  const error = errorOf((await sc.run(testWorkflow([agentNode("n1", { chain: chain(["claude", "opus"]) })]), "n1")).result);
  assert.equal(error.kind, "all_burnt");
  assert.deepEqual((error.detail as { hops: AgentHop[] }).hops.map((h) => h.accountId), ["a1", "a2", "a1", "a2"]);
});

test("a wait for a reset ends on the wall clock when the machine slept through part of it", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1", "alpha")], behaviour: () => [] });
  const resetsAt = limitAt(sc, 3 * HOUR);
  let calls = 0;
  sc.host.behaviour = () => (++calls === 1 ? [{ kind: "limit", resetsAt }] : ok());
  sc.clock.setTimeout(() => sc.clock.suspend(2 * HOUR), HOUR / 2);
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 5 } })]);
  outputOf((await sc.run(wf, "n1")).result);
  assert.ok(sc.clock.now().getTime() - Date.parse(resetsAt) < 2 * 60_000);
});

test("at most 12 hops: a chain of 14 burnt accounts gives up with limit_exceeded", async () => {
  const many = Array.from({ length: 14 }, (_, i) => account("claude", `acc${i}`));
  const sc = new Scenario({ accounts: many, behaviour: () => [{ kind: "limit" }] });
  const error = errorOf((await sc.run(testWorkflow([agentNode("n1")]), "n1")).result);
  assert.equal(error.kind, "limit_exceeded");
  assert.equal((error.detail as { hops: AgentHop[] }).hops.length, 12);
});

test("the cooldown is shared: the next block skips the burnt account", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: byAccount({ a1: [{ kind: "limit" }], a2: ok(), a3: ok() }) });
  const wf = testWorkflow([agentNode("n1"), agentNode("n2")]);
  outputOf((await sc.run(wf, "n1")).result);
  const { result, fc } = await sc.run(wf, "n2");
  const out = outputOf(result);
  assert.equal(out.accountId, "a2", "a1 is cooling down");
  assert.equal(out.hops.length, 1);
  const selection = fc.live().selection!;
  assert.ok(selection.skipped.some((s) => s.accountId === "a1" && s.why === "cooldown"));
});

test("a model the catalogue does not list skips its chain entry (why: catalog) and the next entry runs", async () => {
  const sc = new Scenario({ accounts: [...CLAUDE, ...CODEX], behaviour: () => ok("codex ran") });
  const wf = testWorkflow([agentNode("n1", { chain: chain(["claude", "no-such-model"], ["codex", "gpt-5"]) })]);
  const { result, fc } = await sc.run(wf, "n1");
  const out = outputOf(result);
  assert.equal(out.agent, "codex");
  assert.ok(fc.live().selection!.skipped.some((s) => s.why === "catalog" && s.agent === "claude"));
});

test("wait-for-reset over 48 h with limits that never name a reset: resumed hops are not counted, cooldowns escalate", async () => {
  const sc = new Scenario({ accounts: [account("claude", "a1", "alpha")], behaviour: () => [] });
  const start = sc.clock.now().getTime();
  let calls = 0;
  // 13 limits in a row (no resetsAt, no usage reading → the 1 h fallback, escalating), then the work.
  sc.host.behaviour = () => (++calls <= 13 ? [{ kind: "limit" }] : ok("finally done"));
  const wf = testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 48 }, maxMinutes: 60 })]);
  const out = outputOf((await sc.run(wf, "n1")).result);
  assert.equal(out.text, "finally done");
  assert.equal(sc.host.sessions.size, 1, "always the same session");
  assert.equal(out.hops.length, 14, "more hops than the cap of 12");
  assert.ok(out.hops.slice(1).every((h) => h.via === "resumed" && h.accountId === "a1"));
  const waited = sc.clock.now().getTime() - start;
  // 1 h + 2 h + 4 h × 11 = 47 h: escalated, and still inside the 48 h budget.
  assert.ok(waited >= 47 * HOUR && waited < 48 * HOUR, `waited ${waited / HOUR} h`);
});

test("coolDown keys accountless launches by provider and never reads another quota's reset", async () => {
  const clock = new FakeClock();
  const now = clock.now().getTime();
  const inDays = (d: number): string => new Date(now + d * 24 * HOUR).toISOString();
  // The codex system login and a codex account are burnt for days; nothing else has a reading.
  const burnt = { percent: 100, resetsAt: inDays(5) };
  const usage: UsageResponse = {
    agents: [
      {
        id: "codex",
        available: true,
        stale: false,
        session: null,
        weekly: null,
        asOf: clock.now().toISOString(),
        system: { id: "system", label: "System", available: true, stale: false, session: null, weekly: burnt, asOf: clock.now().toISOString() },
        accounts: [{ id: "c1", label: "c1", available: true, stale: false, session: null, weekly: { percent: 100, resetsAt: inDays(3) }, asOf: clock.now().toISOString() }],
        aggregate: { strategy: "worst-account", accountCount: 1 }
      }
    ]
  };
  const cooldowns = new MemoryCooldowns(clock);
  const deps: FailoverDeps = { usage: staticUsage(usage), accounts: staticAccounts(new FakeChatHost({ clock })), cooldowns, clock };
  const memory = emptyMemory();

  const managed = { agent: "codex", model: "gpt-5", accountId: "c1", chainIndex: 0, options: [], family: "codex", cooldownAccount: "c1" };
  assert.equal(candidateKey(managed), "codex:c1");
  await coolDown(deps, memory, managed, { reason: "usage_limit" });
  assert.equal(cooldowns.entries["codex:c1"]!.until, inDays(3), "a managed account's burnt window still counts");

  const oc = { agent: "opencode", model: "anthropic/claude-sonnet", accountId: "system", chainIndex: 0, options: [], family: "opencode", cooldownAccount: "provider:anthropic" };
  assert.equal(candidateKey(oc), "opencode:provider:anthropic");
  await coolDown(deps, memory, oc, { reason: "usage_limit" });
  assert.equal(cooldowns.entries["opencode:provider:anthropic"]!.until, new Date(now + HOUR).toISOString(), "not the codex system row's 5-day reset");
  assert.equal(cooldowns.entries["codex:system"], undefined, "the codex system login is untouched");
  // A repeat with no known reset escalates.
  await coolDown(deps, memory, oc, { reason: "usage_limit" });
  assert.equal(cooldowns.entries["opencode:provider:anthropic"]!.until, new Date(now + 2 * HOUR).toISOString());
});
