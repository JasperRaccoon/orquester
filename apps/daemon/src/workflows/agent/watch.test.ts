import assert from "node:assert/strict";
import test from "node:test";

import type { EventMessage, SessionSummary } from "@orquester/api";
import { agentChatRoutes, type ChatBusySwitchState, type LatestTurnSummary } from "@orquester/api/agent-chat";

import type { DaemonApi, DaemonMethod, DaemonResponse } from "../../mcp/daemon-api.ts";
import { flush } from "../testing/fakes.ts";
import { takeBaseline } from "./classify.ts";
import { FakeClock } from "./testing/fake-clock.ts";
import { waitForIdle, watchAgent, type GoalResumeWait } from "./watch.ts";

const T0 = Date.parse("2026-11-14T06:00:00.000Z");

const SWITCH: ChatBusySwitchState = {
  commandId: "sw-1",
  fromAccountId: "acc1",
  toAccountId: "acc2",
  startedAt: new Date(T0).toISOString(),
  step: "settling",
  goal: null
};

/** One chat, idle on every other count: settled turn, no requests, no background work. */
const IDLE: SessionSummary = {
  id: "s1",
  kind: "agent-chat",
  refId: "claude",
  title: "chat",
  projectPath: "/w/p",
  cwd: "/w/p",
  cols: 0,
  rows: 0,
  status: "running",
  order: 0,
  createdAt: new Date(T0).toISOString(),
  chatSessionStatus: "ready",
  latestTurn: { turnId: "t1", state: "completed", startedAt: null, completedAt: null },
  backgroundLiveness: null
};

/** A daemon with this one chat, read anew on every request; its thread's turns default to the summary's latest one. */
function fakeApi(chat: { summary: SessionSummary; turns?: LatestTurnSummary[] }): DaemonApi {
  return {
    fsRoot: "/w",
    workspacesDir: "/w",
    async request(method: DaemonMethod, path: string): Promise<DaemonResponse> {
      if (method === "GET" && path === "/api/sessions") return { status: 200, body: [chat.summary] };
      if (method === "GET" && path === agentChatRoutes.thread(chat.summary.id)) {
        return {
          status: 200,
          body: {
            kind: "snapshot",
            thread: { head: { session: { status: "ready", activeTurnId: null } }, turns: chat.turns ?? [chat.summary.latestTurn], pending: { approvals: [], userInputs: [] }, items: [] }
          }
        };
      }
      return { status: 404, body: null };
    },
    subscribe: (_listener: (event: EventMessage) => void) => () => undefined
  } as unknown as DaemonApi;
}

test("a chat a busy account switch fences is not idle: a gate's message waits instead of re-posting into the fence", async () => {
  const wait = (accountSwitch: ChatBusySwitchState | null) =>
    waitForIdle({ api: fakeApi({ summary: { ...IDLE, accountSwitch } }), sessionId: "s1", clock: new FakeClock(T0), signal: new AbortController().signal, until: new Date(T0) });
  assert.equal(await wait(SWITCH), "timeout");
  assert.equal(await wait(null), "idle");
});

test("a busy account switch does not end a watch: the turn it stops is no failure, the turn that continues is watched", async () => {
  const turn = (turnId: string, state: LatestTurnSummary["state"]): LatestTurnSummary => ({ turnId, state, startedAt: null, completedAt: state === "running" ? null : new Date(T0).toISOString() });
  const watch = (goal: ChatBusySwitchState["goal"] = null) => {
    const clock = new FakeClock(T0);
    const chat: Parameters<typeof fakeApi>[0] = { summary: { ...IDLE, latestTurn: turn("t2", "interrupted"), accountSwitch: { ...SWITCH, goal } } };
    const outcome: { value?: Awaited<ReturnType<typeof watchAgent>> } = {};
    const watchOn = async (goalResume?: GoalResumeWait): Promise<void> => {
      const value = await watchAgent({
        api: fakeApi(chat),
        sessionId: "s1",
        baseline: takeBaseline(IDLE, null, new Date(T0)),
        clock,
        signal: new AbortController().signal,
        deadlineAt: new Date(T0 + 3_600_000),
        whenOnlyWatchLoopsRemain: "finish",
        handled: new Set(),
        ...(goalResume ? { goalResume } : {})
      });
      if (value.kind === "goal-resume") return watchOn(value.wait ?? undefined);
      outcome.value = value;
    };
    void watchOn();
    return { clock, chat, outcome };
  };

  const moved = watch();
  await flush();
  assert.equal(moved.outcome.value, undefined, "the switch stopped the turn");
  // The fence lifts with the continue turn posted; the summary still names the stopped one.
  moved.chat.summary = { ...moved.chat.summary, accountSwitch: null };
  moved.chat.turns = [turn("t2", "interrupted"), turn("t3", "running")];
  await moved.clock.advance(10_000);
  assert.equal(moved.outcome.value, undefined, "the thread already has the turn that continues");
  moved.chat.summary = { ...moved.chat.summary, latestTurn: turn("t3", "completed") };
  moved.chat.turns = [turn("t2", "interrupted"), turn("t3", "completed")];
  await moved.clock.advance(15_000);
  assert.deepEqual(moved.outcome.value, { kind: "done" });

  // A goal the switch paused goes on after `/goal resume`, which opens no turn by itself.
  const paused = { objective: "ship", status: "paused", continuing: false } as const;
  const goal = watch("continuing");
  await flush();
  goal.chat.summary = { ...goal.chat.summary, accountSwitch: null, goal: paused };
  await goal.clock.advance(30_000);
  assert.equal(goal.outcome.value, undefined, "the goal is still to go on");
  goal.chat.summary = { ...goal.chat.summary, goal: { ...paused, status: "active", continuing: true } };
  await goal.clock.advance(60_000);
  assert.equal(goal.outcome.value, undefined);
  goal.chat.summary = { ...goal.chat.summary, goal: paused };
  await goal.clock.advance(10_000);
  assert.deepEqual(goal.outcome.value, { kind: "failed", message: "The agent's turn was interrupted." }, "a goal paused again is not waited for");

  // A switch that ends with nothing continuing leaves the stopped turn as the answer.
  const stopped = watch();
  await flush();
  stopped.chat.summary = { ...stopped.chat.summary, accountSwitch: null };
  await stopped.clock.advance(10_000);
  assert.deepEqual(stopped.outcome.value, { kind: "failed", message: "The agent's turn was interrupted." });
});
