// Resumability: a daemon restart at EVERY phase of the agent block — the executor
// persisted its WaitingOn and died before (or right after) the side effect — resumes correctly with a
// new executor, and a re-posted command is deduplicated by the host's receipts (same commandId).

import assert from "node:assert/strict";
import test from "node:test";
import type { AgentChainEntry } from "@orquester/api";
import type { WaitingOn } from "../contracts.ts";
import type { AgentPhase } from "./executor.ts";
import { byAccount, type FakeBehaviour } from "./testing/fake-chat-host.ts";
import { account, agentNode, fakePrompts, SimulatedCrash, testWorkflow } from "./testing/fake-context.ts";
import { errorOf, outputOf, Scenario } from "./testing/scenario.ts";
import { revealSecrets } from "./secret-text.ts";

const FIXED = { strategy: "fixed", includeSystem: false, soonestResetWindow: "weekly", leastUsedMetric: "max", unknownUsage: "last" } as const;
const CLAUDE = [account("claude", "a1", "alpha"), account("claude", "a2", "beta")];
const CODEX = [account("codex", "c1", "cx-one")];
const HOUR = 60 * 60_000;

type Kind = "plain" | "question" | "switch" | "handoff" | "reset";

interface Case {
  kind: Kind;
  phase: AgentPhase;
  occurrence?: number;
  /** Resume from the entry BEFORE the crashed one: the crash lost the persist that followed the side effect. */
  lostAck?: AgentPhase;
}

function setup(kind: Kind): { sc: Scenario; wf: ReturnType<typeof testWorkflow>; expectText: string; expectSessions: number } {
  if (kind === "plain") {
    const sc = new Scenario({ accounts: CLAUDE, behaviour: () => [{ kind: "wait", ms: 3_000 }, { kind: "say", text: "plain done" }] });
    return { sc, wf: testWorkflow([agentNode("n1")]), expectText: "plain done", expectSessions: 1 };
  }
  if (kind === "question") {
    const sc = new Scenario({
      accounts: CLAUDE,
      behaviour: () => [{ kind: "ask", questions: [{ id: "q", header: "Q", question: "Which?", options: [{ label: "x", description: "" }] }] }, { kind: "say", text: "answered" }]
    });
    return { sc, wf: testWorkflow([agentNode("n1")]), expectText: "answered", expectSessions: 1 };
  }
  if (kind === "switch") {
    const behaviour: FakeBehaviour = byAccount({ a1: [{ kind: "say", text: "half" }, { kind: "wait", ms: 5_000 }, { kind: "limit" }], a2: [{ kind: "say", text: "switched done" }] });
    const sc = new Scenario({ accounts: CLAUDE, behaviour });
    return { sc, wf: testWorkflow([agentNode("n1")]), expectText: "switched done", expectSessions: 1 };
  }
  if (kind === "handoff") {
    const sc = new Scenario({ accounts: [CLAUDE[0]!, ...CODEX], behaviour: byAccount({ a1: [{ kind: "limit" }], c1: [{ kind: "say", text: "codex done" }] }) });
    const chain: AgentChainEntry[] = [
      { agent: "claude", model: "opus", accounts: { ...FIXED } },
      { agent: "codex", model: "gpt-5", accounts: { ...FIXED } }
    ];
    return { sc, wf: testWorkflow([agentNode("n1", { chain })]), expectText: "codex done", expectSessions: 2 };
  }
  const sc = new Scenario({ accounts: [CLAUDE[0]!], behaviour: () => [] });
  const resetsAt = new Date(sc.clock.now().getTime() + 2 * HOUR).toISOString();
  let n = 0;
  sc.host.behaviour = () => (++n === 1 ? [{ kind: "limit", resetsAt }] : [{ kind: "say", text: "after reset" }]);
  return { sc, wf: testWorkflow([agentNode("n1", { whenAllBurnt: { kind: "wait-for-reset", maxWaitHours: 4 } })]), expectText: "after reset", expectSessions: 1 };
}

const CASES: Case[] = [
  { kind: "plain", phase: "selecting" },
  { kind: "plain", phase: "creating" },
  { kind: "plain", phase: "sending" },
  { kind: "plain", phase: "watching" },
  { kind: "plain", phase: "output" },
  // The create's answer is lost: the session exists, the persist naming it never landed.
  { kind: "plain", phase: "sending", lostAck: "creating" },
  // The turn was posted, the persist of `watching` never landed: the re-post is deduplicated.
  { kind: "plain", phase: "watching", lostAck: "sending" },
  { kind: "question", phase: "answering" },
  { kind: "question", phase: "watching", occurrence: 2, lostAck: "answering" },
  { kind: "switch", phase: "interrupting" },
  { kind: "switch", phase: "waiting-idle" },
  { kind: "switch", phase: "failing-over" },
  { kind: "switch", phase: "switching" },
  { kind: "switch", phase: "sending", occurrence: 2, lostAck: "switching" },
  { kind: "switch", phase: "sending", occurrence: 2 },
  { kind: "switch", phase: "watching", occurrence: 2 },
  { kind: "handoff", phase: "handing-off" },
  { kind: "handoff", phase: "creating", occurrence: 2 },
  { kind: "handoff", phase: "sending", occurrence: 2, lostAck: "creating" },
  { kind: "reset", phase: "waiting-reset" },
  { kind: "reset", phase: "failing-over", occurrence: 2 },
  { kind: "reset", phase: "sending", occurrence: 2 }
];

for (const c of CASES) {
  const name = `restart at ${c.phase}${c.occurrence ? ` #${c.occurrence}` : ""} (${c.kind})${c.lostAck ? `, the ack after ${c.lostAck} lost` : ""}`;
  test(name, async () => {
    const { sc, wf, expectText, expectSessions } = setup(c.kind);
    const run = await sc.runWithRestart(wf, "n1", { phase: c.phase, ...(c.occurrence ? { occurrence: c.occurrence } : {}) }, {
      ...(c.lostAck
        ? {
            pickResume: (persisted: (WaitingOn | undefined)[]) =>
              [...persisted].reverse().find((p): p is WaitingOn => p?.kind === "agent" && p.phase === c.lostAck)
          }
        : {})
    });
    assert.equal(run.crashed, true, "the scenario reached the phase");
    const out = outputOf(run.result);
    assert.equal(out.text, expectText);
    assert.equal(sc.host.sessions.size, expectSessions, "no session created twice");
    const sessions = [...sc.host.sessions.values()];
    const userMessages = sessions.flatMap((s) => s.items.filter((item) => item.kind === "message" && item.role === "user"));
    assert.equal(userMessages.length, c.kind === "plain" || c.kind === "question" ? 1 : 2, "restart does not submit another user message");
    if (c.lostAck && c.lostAck !== "creating") {
      const commands = sessions.flatMap((s) => s.commands);
      const replay = commands.find((cmd) => cmd.deduped);
      assert.ok(replay, "the lost response causes a repost");
      const original = commands.find((cmd) => !cmd.deduped && cmd.body.commandId === replay.body.commandId);
      assert.ok(original, "a repost uses the command ID emitted before the restart");
      assert.deepEqual(replay.body, original.body, "the command payload is unchanged across restart");
    }
    assert.equal(run.second!.persisted.at(-1), undefined, "the resumed run clears its waitingOn");
  });
}

test("a persisted state this version cannot read ends the block interrupted", async () => {
  const { sc, wf } = setup("plain");
  const fc = sc.context(wf, "n1", {
    resumeFrom: { kind: "agent", sessionId: "", commandId: "", command: "turn", baseline: null, deadlineAt: new Date().toISOString(), phase: "weird", state: { v: 99 } }
  });
  const result = await sc.clock.drive(sc.executor().execute(fc.ctx));
  assert.equal(errorOf(result).kind, "interrupted");
});

test("the deadline is wall-clock: a resumed block does not get its maxMinutes again", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: () => [{ kind: "hang" }] });
  const wf = testWorkflow([agentNode("n1", { maxMinutes: 30 })]);
  const start = sc.clock.now().getTime();
  const first = sc.context(wf, "n1", { crashAt: { phase: "watching" } });
  await assert.rejects(sc.clock.drive(sc.executor().execute(first.ctx)), SimulatedCrash);
  await sc.clock.advance(10 * 60_000);
  const resumed = sc.context(wf, "n1", { resumeFrom: first.persisted.at(-1)! });
  const result = await sc.clock.drive(sc.executor().execute(resumed.ctx));
  assert.equal(errorOf(result).kind, "timeout");
  assert.equal(sc.clock.now().getTime() - start, 30 * 60_000);
});

test("a restart while a switched chat's paused goal is to go on keeps waiting for it", async () => {
  const sc = new Scenario({ accounts: CLAUDE, behaviour: (t) => (t.turnNumber === 1 ? [{ kind: "hang" }] : [{ kind: "say", text: "goal reached" }]) });
  const session = () => sc.host.sessionsOwnedBy("n1")[0]!;
  const post = (name: string, body: Record<string, unknown>) => sc.host.request("POST", `/api/sessions/${session().id}/${name}`, { body: { commandId: `switch-${name}`, ...body } });
  const paused = { objective: "ship", status: "paused", continuing: false } as const;
  sc.clock.setTimeout(() => {
    session().accountSwitch = { commandId: "sw-1", fromAccountId: "a1", toAccountId: "a2", startedAt: sc.clock.now().toISOString(), step: "settling", goal: "continuing" };
    session().goal = paused;
    void post("interrupt", {}).then(() => post("account", { accountId: "a2" }));
  }, 1_000);
  // The goal's minute runs from the switch's end: it goes on 50 s after that, over a minute after the switch began.
  sc.clock.setTimeout(() => { session().accountSwitch = null; }, 50_000);
  sc.clock.setTimeout(() => {
    session().goal = null;
    void post("turn", { input: "go on" });
  }, 100_000);
  // The switch is over (its last wait is the third time the block persists that it watches), the goal still paused.
  const run = await sc.runWithRestart(testWorkflow([agentNode("n1")]), "n1", { phase: "watching", occurrence: 3 });
  assert.equal(run.crashed, true);
  assert.equal(session().accountSwitch, null);
  const out = outputOf(run.result);
  assert.equal(out.text, "goal reached");
  assert.equal(out.accountId, "a2");
});

// Secrets: the state the block persists (WaitingOn → run.json, unredacted) never holds a
// secret's value — only its marker; the POSTed body carries the real value, a resumed send too.
const SECRET = "tok-9f8e7d6c5b4a";
const SECRET_WF = () =>
  testWorkflow([agentNode("n1", { prompt: { kind: "text", text: "Deploy with token {{ secrets.API_TOKEN }} under API_TOKEN now." } })]);

for (const phase of ["creating", "sending"] as const) {
  test(`a secret in the prompt is never persisted, and a restart at ${phase} still sends the real value`, async () => {
    const sc = new Scenario({ accounts: CLAUDE, behaviour: () => [{ kind: "say", text: "deployed" }] });
    // A secret value equal to another secret's name must not corrupt its persisted marker.
    const run = await sc.runWithRestart(SECRET_WF(), "n1", { phase }, { extra: { secrets: { API_TOKEN: SECRET, NAME: "API_TOKEN" } } });
    assert.equal(run.crashed, true);
    assert.equal(outputOf(run.result).text, "deployed");
    for (const persisted of [...run.first.persisted, ...run.second!.persisted]) {
      assert.ok(!JSON.stringify(persisted ?? null).includes(SECRET), `persisted state holds the secret: ${JSON.stringify(persisted)}`);
    }
    const sent = sc.host.turnLog.map((t) => t.input);
    assert.equal(sent.length, 1);
    assert.ok(sent[0]!.startsWith(`Deploy with token ${SECRET} under API_TOKEN now.`), sent[0]);
    assert.ok(!sent[0]!.includes(""), "no marker reaches the agent");
  });
}

test("a secret changed by a filter is never persisted either, and is sent as the filter makes it", async () => {
  const pem = 'tok-"line one"\nline {branch} two\n';
  const text = "{{ secrets.PEM | json }} {{ secrets.PEM | trim | upper }} {{ secrets.PEM }}{{ secrets.GONE | default(\"none\") }}";
  const sc = new Scenario({ accounts: CLAUDE });
  const run = await sc.runWithRestart(testWorkflow([agentNode("n1", { prompt: { kind: "text", text } })]), "n1", { phase: "sending" }, { extra: { secrets: { PEM: pem } } });
  outputOf(run.result);
  for (const persisted of [...run.first.persisted, ...run.second!.persisted]) assert.doesNotMatch(JSON.stringify(persisted ?? null), /line one|two/i);
  const sent = sc.host.turnLog[0]!.input;
  assert.ok(sent.startsWith(`${JSON.stringify(pem)} ${pem.trim().toUpperCase()} ${pem}none\n\n`), sent);
});

test("a handoff prompt carrying the secret keeps it out of the state and sends the real value", async () => {
  const sc = new Scenario({ accounts: [CLAUDE[0]!, ...CODEX], behaviour: byAccount({ a1: [{ kind: "say", text: `I used ${SECRET.toUpperCase()}` }, { kind: "limit" }], c1: [{ kind: "say", text: "codex done" }] }) });
  const chain: AgentChainEntry[] = [
    { agent: "claude", model: "opus", accounts: { ...FIXED } },
    { agent: "codex", model: "gpt-5", accounts: { ...FIXED } }
  ];
  const wf = testWorkflow([agentNode("n1", { chain, prompt: { kind: "text", text: "Use {{ secrets.API_TOKEN }}. {{ secrets.API_TOKEN | upper }}" } })]);
  const run = await sc.runWithRestart(wf, "n1", { phase: "creating", occurrence: 2 }, { extra: { secrets: { API_TOKEN: SECRET } } });
  assert.equal(outputOf(run.result).text, "codex done");
  for (const persisted of [...run.first.persisted, ...run.second!.persisted]) assert.ok(!JSON.stringify(persisted ?? null).toLowerCase().includes(SECRET));
  const handoff = sc.host.turnLog.find((t) => t.refId === "codex")!.input;
  assert.ok(handoff.startsWith(`Use ${SECRET}. ${SECRET.toUpperCase()}\n`), handoff);
  assert.ok(handoff.includes(`I used ${SECRET.toUpperCase()}`), handoff);
});

test("a secret filtered inside a saved prompt's body is kept out of a handoff's state too", async () => {
  const said = `I used ${SECRET.toUpperCase()}`;
  const sc = new Scenario({
    accounts: [CLAUDE[0]!, ...CODEX],
    behaviour: byAccount({ a1: [{ kind: "say", text: said }, { kind: "limit" }], c1: [{ kind: "say", text: "codex done" }] }),
    prompts: fakePrompts({ saved: { p1: { title: "Deploy", body: "Use {{ secrets.API_TOKEN | upper }}." } } })
  });
  const chain: AgentChainEntry[] = [
    { agent: "claude", model: "opus", accounts: { ...FIXED } },
    { agent: "codex", model: "gpt-5", accounts: { ...FIXED } }
  ];
  const { result, fc } = await sc.run(testWorkflow([agentNode("n1", { chain, prompt: { kind: "saved", promptId: "p1" } })]), "n1", { secrets: { API_TOKEN: SECRET } });
  assert.equal(outputOf(result).text, "codex done");
  for (const persisted of fc.persisted) assert.ok(!JSON.stringify(persisted ?? null).toLowerCase().includes(SECRET));
  assert.ok(sc.host.turnLog.find((t) => t.refId === "codex")!.input.includes(said));
});

test("a marker for a secret that no longer exists is sent as nothing", () => {
  assert.equal(revealSecrets("a \uE000GONE\uE001 b", {}), "a  b");
});
