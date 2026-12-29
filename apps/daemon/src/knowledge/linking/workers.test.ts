import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, describe, it } from "node:test";
import { FakeClock, flushAsync } from "../../workflows/agent/testing/fake-clock.ts";
import { InboxBroker } from "./inbox.ts";
import { FakeWorkerPort, writeMykgTask, type FakeAccountBehaviour } from "./testing.ts";
import { WorkerPool, WorkerStartError, type WorkerPoolEvent } from "./workers.ts";

const roots: string[] = [];
after(async () => {
  await Promise.all(roots.map((root) => rm(root, { recursive: true, force: true })));
});

interface Harness {
  clock: FakeClock;
  broker: InboxBroker;
  port: FakeWorkerPort;
  pool: WorkerPool;
  events: WorkerPoolEvent[];
  addTasks(count: number, system?: string): Promise<string[]>;
  /** Resolves once a pool event matches (event-driven). */
  untilEvent(predicate: (event: WorkerPoolEvent) => boolean): Promise<WorkerPoolEvent>;
}

async function harness(options: {
  accounts?: string[];
  behaviour?: Record<string, FakeAccountBehaviour>;
  concurrency?: number;
  budget?: { tasks: number; tokens: number };
  mode?: "auto" | "manual";
}): Promise<Harness> {
  const dir = await mkdtemp(join(tmpdir(), "orq-workers-"));
  roots.push(dir);
  const clock = new FakeClock("2026-10-23T10:00:00.000Z");
  const broker = new InboxBroker({ clock, watch: null, ...(options.budget ? { budget: options.budget } : {}) });
  await broker.attach(dir);
  const port = new FakeWorkerPort(options.accounts ?? ["a1", "a2"], () => clock.now(), options.behaviour ?? {});
  port.mode = options.mode ?? "auto";
  port.broker = () => broker;
  const events: WorkerPoolEvent[] = [];
  const waiters = new Set<(event: WorkerPoolEvent) => void>();
  const pool = new WorkerPool({
    port,
    broker,
    runId: "kr_1",
    concurrency: options.concurrency ?? 2,
    clock,
    onEvent: (event) => {
      events.push(event);
      for (const waiter of [...waiters]) waiter(event);
    }
  });
  let n = 0;
  return {
    clock,
    broker,
    port,
    pool,
    events,
    untilEvent(predicate) {
      const seen = events.find(predicate);
      if (seen) return Promise.resolve(seen);
      return new Promise((resolve) => {
        const waiter = (event: WorkerPoolEvent): void => {
          if (!predicate(event)) return;
          waiters.delete(waiter);
          resolve(event);
        };
        waiters.add(waiter);
      });
    },
    async addTasks(count, system = "SYSTEM") {
      const ids: string[] = [];
      for (let i = 0; i < count; i += 1) {
        ids.push(await writeMykgTask(join(dir, "agent_inbox"), { system, user: `FILE ke_${n}.md\nbody`, step: "pass2", context: `pass2 ${n}`, createdAt: `2026-10-23T10:00:${String(n).padStart(2, "0")}Z` }));
        n += 1;
      }
      await broker.rescan();
      return ids;
    }
  };
}

/** Resolves once the broker accepted `count` answers (event-driven). */
function untilAnswered(h: Harness, count: number): Promise<void> {
  if (h.broker.counts().answered >= count) return Promise.resolve();
  return new Promise((resolve) => {
    const check = (): void => {
      if (h.broker.counts().answered < count) return;
      h.broker.events.off("answered", check);
      resolve();
    };
    h.broker.events.on("answered", check);
  });
}

/** Lets the fake chats answer `count` tasks, then ends the run so parked calls return. */
async function drain(h: Harness, count: number): Promise<void> {
  await untilAnswered(h, count);
  h.broker.finish("run-finished");
  await h.pool.settle(60_000);
  await flushAsync(10);
}

describe("WorkerPool", () => {
  it("starts chats only for tasks no chat will take, up to the concurrency", async () => {
    const h = await harness({ mode: "manual", concurrency: 2 });
    h.pool.reconcile();
    await flushAsync();
    assert.equal(h.port.sessions.length, 0, "an empty inbox costs nothing");
    await h.addTasks(1);
    await flushAsync();
    assert.equal(h.port.sessions.length, 1, "one task, one chat");
    await h.addTasks(4);
    await flushAsync();
    assert.equal(h.port.sessions.length, 2, "never more than the concurrency");
    assert.deepEqual(
      h.events.filter((e) => e.kind === "worker").map((e) => e.kind === "worker" && e.record.state),
      ["running", "running"]
    );
  });

  it("tells each pick how many chats every account already runs or starts, a burst of starts included", async () => {
    const h = await harness({ mode: "manual", concurrency: 3 });
    await h.addTasks(3);
    await flushAsync();
    assert.equal(h.port.sessions.length, 3);
    assert.deepEqual(h.port.busySeen, [{}, { a1: 1 }, { a1: 2 }]);
    h.port.sessions[0]!.end({ kind: "done" });
    await h.untilEvent((e) => e.kind === "worker" && e.record.sessionId === h.port.sessions[0]!.id && e.record.state !== "running");
    await h.addTasks(1);
    await flushAsync();
    assert.deepEqual(h.port.busySeen.at(-1), { a1: 2 }, "an ended chat no longer counts");
  });

  it("answers every task, retiring each chat at its budget and starting a fresh one while tasks remain", async () => {
    const h = await harness({ concurrency: 1, budget: { tasks: 2, tokens: 1_000_000 } });
    await h.addTasks(5);
    await drain(h, 5);
    assert.equal(h.broker.counts().answered, 5);
    assert.deepEqual(h.port.sessions.map((s) => s.answered.length), [2, 2, 1]);
    assert.ok(h.port.sessions.every((s) => s.stopped?.interrupt === false), "a chat that ended its turn is closed, not interrupted");
    // Instructions once per chat.
    assert.deepEqual(h.port.sessions[0]!.seenInstructions, ["SYSTEM", null]);
    assert.deepEqual(h.port.sessions[1]!.seenInstructions, ["SYSTEM", null]);
    const tokens = h.events.filter((e) => e.kind === "tokens");
    assert.equal(tokens.length, 3);
    assert.equal(h.pool.size, 0);
  });

  it("reads each chat's usage BEFORE stopping it (stopping deletes the chat and its usage): tokens are counted", async () => {
    const h = await harness({ concurrency: 1, budget: { tasks: 2, tokens: 1_000_000 } });
    await h.addTasks(3);
    await drain(h, 3);
    const tokens = h.events.filter((e) => e.kind === "tokens");
    assert.deepEqual(
      tokens.map((e) => e.kind === "tokens" && [e.sessionId, e.in, e.out]),
      [
        ["w1", 2000, 200],
        ["w2", 1000, 100]
      ]
    );
    for (const session of h.port.sessions) {
      const usage = h.port.calls.indexOf(`usage:${session.id}`);
      const stop = h.port.calls.indexOf(`stop:${session.id}`);
      assert.ok(usage >= 0 && usage < stop, `usage read before stop for ${session.id}: ${h.port.calls.join(", ")}`);
    }
  });

  it("stop() interrupts a working chat's turn and lets it end before reading its usage: the last turn's tokens count", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    await h.addTasks(1);
    await flushAsync();
    const chat = h.port.sessions[0]!;
    chat.answered.push("earlier-task");
    chat.runningTurn = { in: 500, out: 50 }; // reported only once the turn ends
    await h.pool.stop();
    assert.deepEqual(
      h.events.filter((e) => e.kind === "tokens").map((e) => e.kind === "tokens" && [e.sessionId, e.in, e.out]),
      [[chat.id, 1500, 150]]
    );
    assert.deepEqual(
      h.port.calls.filter((call) => call.endsWith(`:${chat.id}`)),
      [`interrupt:${chat.id}`, `usage:${chat.id}`, `stop:${chat.id}`],
      "interrupt (and its turn ended), then usage, then close"
    );
  });

  it("a chat that failed mid-turn is interrupted before its usage is read; one that finished is not interrupted", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    await h.addTasks(2);
    await flushAsync();
    const failing = h.port.sessions[0]!;
    failing.runningTurn = { in: 300, out: 30 };
    failing.end({ kind: "failed", message: "crashed" });
    await h.untilEvent((e) => e.kind === "worker" && e.record.sessionId === failing.id && e.record.state === "failed");
    assert.deepEqual(
      h.events.filter((e) => e.kind === "tokens" && e.sessionId === failing.id).map((e) => e.kind === "tokens" && e.in),
      [300]
    );
    assert.deepEqual(
      h.port.calls.filter((call) => call.endsWith(`:${failing.id}`)),
      [`interrupt:${failing.id}`, `usage:${failing.id}`, `stop:${failing.id}`]
    );
    await flushAsync();
    const done = h.port.sessions[1]!;
    done.end({ kind: "done" });
    await h.untilEvent((e) => e.kind === "worker" && e.record.sessionId === done.id && e.record.state === "done");
    assert.deepEqual(
      h.port.calls.filter((call) => call.endsWith(`:${done.id}`)),
      [`usage:${done.id}`, `stop:${done.id}`]
    );
    await h.pool.stop();
  });

  it("a usage limit cools the account down and fails over to another account", async () => {
    const h = await harness({
      concurrency: 1,
      accounts: ["a1", "a2"],
      behaviour: { a1: { limitAfter: 1, resetsAt: "2026-10-23T15:00:00.000Z" } }
    });
    await h.addTasks(3);
    await drain(h, 3);
    assert.deepEqual(h.port.coolDowns, [{ accountId: "a1", resetsAt: "2026-10-23T15:00:00.000Z" }]);
    assert.deepEqual(h.port.sessions.map((s) => [s.accountId, s.answered.length]), [["a1", 1], ["a2", 2]]);
    assert.equal(h.port.sessions[0]!.stopped?.interrupt, true, "the limited chat is interrupted and closed");
    assert.equal(h.broker.counts().answered, 3, "the task it held went to the next chat");
  });

  it("pauses with resumesAt when every account is limited, and resumes at the reset", async () => {
    const h = await harness({ concurrency: 1, accounts: ["a1"], behaviour: { a1: { limitAfter: 1, resetsAt: "2026-10-23T11:00:00.000Z" } } });
    await h.addTasks(2);
    const paused = await h.untilEvent((e) => e.kind === "paused");
    assert.deepEqual(paused, { kind: "paused", reason: "usage-limit", resumesAt: "2026-10-23T11:00:00.000Z", message: "Every account is at its limit." });
    assert.equal(h.pool.isPaused(), true);
    assert.equal(h.port.sessions.length, 1);
    h.port.behaviour.a1 = {};
    await h.clock.advance(60 * 60_000);
    await h.untilEvent((e) => e.kind === "resumed");
    await drain(h, 2);
    assert.equal(h.port.sessions.length, 2);
    assert.equal(h.broker.counts().answered, 2);
  });

  it("a run that ends while the pool is paused leaves no timer behind", async () => {
    const h = await harness({ concurrency: 1, accounts: ["a1"], behaviour: { a1: { limitAfter: 1, resetsAt: "2026-10-23T11:00:00.000Z" } } });
    await h.addTasks(2);
    await h.untilEvent((e) => e.kind === "paused");
    await flushAsync(10);
    h.broker.finish("run-finished");
    await h.pool.settle(60_000);
    const after = h.events.length;
    await h.clock.advance(2 * 60 * 60_000);
    await flushAsync(10);
    assert.deepEqual(h.events.slice(after), [], "no resume (or anything else) after the run ended");
  });

  it("says no-account when there is no Claude account at all", async () => {
    const h = await harness({ concurrency: 1, accounts: [] });
    await h.addTasks(1);
    await flushAsync();
    assert.deepEqual(h.events.at(-1), { kind: "paused", reason: "no-account", resumesAt: null, message: "No Claude account." });
  });

  it("a chat that fails mid-task has its lease reassigned to a new chat", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    const [id] = await h.addTasks(1);
    await flushAsync();
    const first = h.port.sessions[0]!;
    const taken = await h.broker.next(first.id);
    assert.equal(taken.kind === "task" && taken.task.taskId, id);
    first.end({ kind: "failed", message: "the CLI crashed" });
    await flushAsync(20);
    assert.equal(h.port.sessions.length, 2, "a replacement chat starts for the released task");
    const again = await h.broker.next(h.port.sessions[1]!.id);
    assert.equal(again.kind === "task" && again.task.taskId, id);
  });

  it("chats that end their turn while holding a task count as failures: no endless restarts on a task nobody answers", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    const [id] = await h.addTasks(1);
    for (let round = 0; round < 6; round += 1) {
      await flushAsync(20);
      const chat = h.port.sessions[round];
      if (!chat) break;
      const taken = await h.broker.next(chat.id);
      assert.equal(taken.kind === "task" && taken.task.taskId, id);
      // The chat gives up on it (it ends its turn without submitting).
      chat.end({ kind: "done" });
    }
    await flushAsync(20);
    assert.equal(h.port.sessions.length, 3, "three chats tried it, no fourth is started");
    assert.deepEqual(
      h.events.filter((e) => e.kind === "error").map((e) => e.kind === "error" && e.message),
      ["Worker chats keep ending without answering their task."]
    );
  });

  it("an answer restarts the streak, even from a chat that keeps running: give-ups between answers never end the run", async () => {
    const h = await harness({ mode: "manual", concurrency: 2 });
    const [hard] = await h.addTasks(5);
    await flushAsync(20);
    let giver = h.port.sessions[0]!;
    const steady = h.port.sessions[1]!;
    assert.equal((await h.broker.next(giver.id)).kind === "task", true);
    let held = await h.broker.next(steady.id);
    for (let round = 0; round < 3; round += 1) {
      // The steady chat answers and goes on; then the chat on the hard task gives up on it.
      const submitted = await h.broker.submit(steady.id, held.kind === "task" ? held.task.taskId : "", "{}");
      assert.ok(submitted.accepted);
      held = submitted.next;
      giver.end({ kind: "done" });
      await flushAsync(20);
      giver = h.port.sessions.at(-1)!;
      const taken = await h.broker.next(giver.id);
      assert.equal(taken.kind === "task" && taken.task.taskId, hard);
    }
    assert.deepEqual(h.events.filter((e) => e.kind === "error"), [], "three chats gave up, but never three in a row");
    assert.equal(h.port.sessions.length, 5);
  });

  it("gives up with an error after repeated start failures", async () => {
    const h = await harness({ concurrency: 1 });
    h.port.failStarts = 5;
    await h.addTasks(1);
    await h.clock.advance(60_000);
    assert.deepEqual(h.events.filter((e) => e.kind === "error").map((e) => e.kind === "error" && e.message), ["Worker chats could not be started: create refused"]);
  });

  it("a fatal start error (the profile cannot be prepared) stops the pool at once", async () => {
    const h = await harness({ concurrency: 1 });
    h.port.start = async () => {
      throw new WorkerStartError("The Knowledge indexer profile could not be prepared: disk full", true);
    };
    await h.addTasks(1);
    await flushAsync();
    assert.deepEqual(h.events.at(-1), { kind: "error", message: "The Knowledge indexer profile could not be prepared: disk full" });
  });

  it("stop() interrupts and closes every chat", async () => {
    const h = await harness({ mode: "manual", concurrency: 2 });
    await h.addTasks(2);
    await flushAsync();
    await h.pool.stop();
    assert.ok(h.port.sessions.length === 2 && h.port.sessions.every((s) => s.stopped?.interrupt === true));
    assert.equal(h.pool.size, 0);
  });

  it("settle() ends with a chat whose start finishes after stop(), not at its timeout", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    const start = h.port.start.bind(h.port);
    let created = (): void => undefined;
    const creating = new Promise<void>((resolve) => (created = resolve));
    h.port.start = async (input) => {
      await creating;
      return start(input);
    };
    await h.addTasks(1);
    await flushAsync();
    await h.pool.stop();
    const interrupt = h.port.interrupt.bind(h.port);
    let ended = (): void => undefined;
    const ending = new Promise<void>((resolve) => (ended = resolve));
    h.port.interrupt = async (sessionId) => {
      await ending;
      return interrupt(sessionId);
    };
    let settled = 0;
    const settle = (): void => void h.pool.settle(120_000).then(() => (settled += 1));
    settle();
    created();
    await flushAsync(20);
    settle();
    await flushAsync(20);
    assert.equal(settled, 0, "the late chat is still being closed");
    ended();
    await flushAsync(20);
    assert.equal(h.port.sessions[0]!.stopped?.interrupt, true, "the late chat is closed");
    assert.equal(settled, 2, "no clock time passed");
  });

  it("adopts a chat from before a restart that still works, and closes one that does not", async () => {
    const h = await harness({ concurrency: 2 });
    h.port.running.add("old-1");
    await h.pool.adopt([
      { sessionId: "old-1", accountId: "a1", runId: "kr_1", state: "running", tasks: 0, startedAt: "t", finishedAt: null },
      { sessionId: "old-2", accountId: "a1", runId: "kr_1", state: "running", tasks: 3, startedAt: "t", finishedAt: null },
      { sessionId: "other-run", accountId: "a1", runId: "kr_0", state: "running", tasks: 0, startedAt: "t", finishedAt: null }
    ]);
    await h.addTasks(1);
    await drain(h, 1);
    assert.equal(h.port.sessions.length, 1, "no new chat beside the adopted one");
    assert.ok(h.port.sessions.some((s) => s.id === "old-1" && s.answered.length === 1), "the adopted chat picked the task up");
    const closed = h.events.filter((e) => e.kind === "worker" && e.record.sessionId === "old-2");
    assert.equal(closed.length === 1 && closed[0]!.kind === "worker" && closed[0]!.record.state, "done");
  });

  it("keeps an adopted chat whose state cannot be read, and cools its account down when it hits its limit", async () => {
    const h = await harness({ mode: "manual", concurrency: 1 });
    h.port.isRunning = async () => {
      throw new Error("The agent host is not running.");
    };
    await h.pool.adopt([{ sessionId: "old-1", accountId: "a1", runId: "kr_1", state: "running", tasks: 0, startedAt: "t", finishedAt: null }]);
    assert.deepEqual(h.port.calls, [], "neither read nor closed");
    await h.addTasks(1);
    h.port.sessions[0]!.end({ kind: "limit", reason: "usage_limit", resetsAt: "2026-10-23T15:00:00.000Z", message: "You've hit your limit" });
    await flushAsync(20);
    assert.deepEqual(h.port.coolDowns, [{ accountId: "a1", resetsAt: "2026-10-23T15:00:00.000Z" }]);
    assert.deepEqual(h.port.sessions.slice(1).map((s) => s.accountId), ["a2"], "another account takes over");
  });
});
