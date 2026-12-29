import assert from "node:assert/strict";
import { describe, test } from "node:test";

import type { NodeExecutionContext, NodeExecutorRegistry, NodeResult, PersistedRun } from "./contracts.ts";
import { createHttpExecutor } from "./nodes/http.ts";
import {
  controlledExecutor,
  edge,
  FakeProjects,
  flush,
  HeldRunStore,
  InMemoryRunStore,
  node,
  workflow
} from "./testing/fakes.ts";
import { createHarness, restartable, scripted, type Harness } from "./testing/harness.ts";

const T = (id = "T") => node(id, "trigger.manual");

/** The run on disk the parent's block started. */
function childOf(store: InMemoryRunStore, runId: string, nodeId: string): PersistedRun {
  return [...store.runs.values()].find((run) => run.parentRunId === runId && run.triggerPayload?.kind === "subworkflow" && run.triggerPayload.parentNodeId === nodeId)!;
}

/** Rewinds the block to "running, with nothing recorded of what it did". */
async function cutOff(store: InMemoryRunStore, runId: string, nodeId: string): Promise<void> {
  const saved = (await store.load(runId))!;
  const block = saved.blocks[nodeId]!;
  block.status = "running";
  delete block.output;
  delete block.handle;
  delete block.endedAt;
  delete block.waitingOn;
  await store.save(saved);
}

/** Rewinds an ended run to "running". */
async function reopen(store: InMemoryRunStore, runId: string): Promise<void> {
  const saved = (await store.load(runId))!;
  saved.status = "running";
  delete saved.endedAt;
  await store.save(saved);
}

/** Re-keys the child as an older build recorded it: a minted id, no `parentAttempt`. */
function makeLegacy(store: InMemoryRunStore, runId: string, nodeId: string): void {
  const child = childOf(store, runId, nodeId);
  store.runs.delete(child.id);
  delete child.parentAttempt;
  child.id = "legacy-child";
  store.runs.set(child.id, child);
}

async function blockOf(h: Harness, runId: string, nodeId: string) {
  return (await h.runStore.load(runId))!.blocks[nodeId]!;
}

describe("engine: resume after a restart", () => {
  test("a Wait block's timer resumes at the same wall-clock instant", async () => {
    const env = restartable([workflow("w1", [T(), node("W", "wait", { kind: "duration", minutes: 10 }), node("A", "code")], [edge("T", "W"), edge("W", "A")])]);
    const first = env.boot({ code: scripted("code") });
    const { runId } = await first.engine.run("w1", { input: 7 });
    await flush();
    const waiting = await blockOf(first, runId!, "W");
    assert.equal(waiting.status, "waiting");
    assert.deepEqual(waiting.waitingOn, { kind: "timer", until: "2026-09-28T10:10:00.000Z", purpose: "wait" });
    assert.equal(waiting.waitingUntil, "2026-09-28T10:10:00.000Z");
    await first.engine.stop();
    env.shared.clock.jump(4 * 60_000);

    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    await env.shared.clock.advance(5 * 60_000);
    assert.equal((await second.runStore.load(runId!))!.status, "running", "not before the original instant");
    await env.shared.clock.advance(60_000);
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(code.seen, ["A"]);
    assert.deepEqual((await blockOf(second, runId!, "W")).output, { kind: "manual", input: 7 });
  });

  test("a retry delay resumes, then the next attempt runs", async () => {
    const env = restartable([workflow("w1", [T(), node("A", "code", {}, { retry: { maxTries: 2, delaySeconds: 120 } })], [edge("T", "A")])]);
    const first = env.boot({ code: scripted("code", { A: () => ({ status: "failed", error: { kind: "exception", message: "once" } }) }) });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    assert.equal((await blockOf(first, runId!, "A")).waitingOn?.kind, "timer");
    await first.engine.stop();

    const code = scripted("code", { A: (ctx) => ({ status: "succeeded", output: ctx.attempt }) });
    const second = env.boot({ code });
    await second.engine.resume();
    await env.shared.clock.advance(120_000);
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    const block = await blockOf(second, runId!, "A");
    assert.equal(block.attempt, 2);
    assert.equal(block.output, 2);
  });

  test("a code process that ended while the daemon was down: its exit.json is read", async () => {
    const env = restartable([workflow("w1", [T(), node("A", "code")], [edge("T", "A")])]);
    const first = env.boot();
    const { runId } = await first.engine.run("w1", {});
    await flush();
    await first.engine.stop();
    env.shared.sandbox.vanish(env.shared.sandbox.last().handle.pid, {
      code: 0,
      signal: null,
      timedOut: false,
      stdoutBytes: 3,
      stderrBytes: 0,
      result: { ok: false, error: { message: "thrown", stack: "at x" } }
    });
    const second = env.boot();
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.deepEqual((await blockOf(second, runId!, "A")).error, { kind: "exception", message: "thrown", detail: { stack: "at x" } });
  });

  test("a process gone without a record is interrupted — retried when the policy allows", async () => {
    const wf = (retry?: { maxTries: number; delaySeconds: number }) =>
      workflow("w1", [T(), node("A", "code", {}, retry ? { retry } : {})], [edge("T", "A")]);
    for (const retry of [undefined, { maxTries: 2, delaySeconds: 0 }]) {
      const env = restartable([wf(retry)]);
      const first = env.boot();
      const { runId } = await first.engine.run("w1", {});
      await flush();
      await first.engine.stop();
      env.shared.sandbox.vanish(env.shared.sandbox.last().handle.pid, null);
      const second = env.boot();
      await second.engine.resume();
      await flush();
      if (!retry) {
        const result = await second.engine.waitForRun(runId!);
        assert.equal(result.status, "failed");
        assert.equal((await blockOf(second, runId!, "A")).error?.kind, "interrupted");
      } else {
        assert.equal(env.shared.sandbox.processes.length, 2, "a second attempt spawned");
        env.shared.sandbox.finish(env.shared.sandbox.last().handle.pid, {
          code: 0,
          signal: null,
          timedOut: false,
          stdoutBytes: 0,
          stderrBytes: 0,
          result: { ok: true, value: "second" }
        });
        const result = await second.engine.waitForRun(runId!);
        assert.equal(result.status, "succeeded");
        assert.equal((await blockOf(second, runId!, "A")).attempt, 2);
      }
    }
  });

  test("a filtered secret stays redacted in a child that was running over the restart", async () => {
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c", input: "{{ secrets.KEY | upper }}" })], [edge("T", "S")]),
      workflow("c", [T(), node("A", "code")], [edge("T", "A")])
    ]);
    await env.shared.secrets.set("KEY", "s3cret-key", "p");
    const first = env.boot();
    const { runId } = await first.engine.run("p", {});
    await flush();
    await first.engine.stop();
    env.shared.sandbox.vanish(env.shared.sandbox.last().handle.pid, {
      code: 0,
      signal: null,
      timedOut: false,
      stdoutBytes: 0,
      stderrBytes: 0,
      result: { ok: true, value: "given S3CRET-KEY" }
    });
    const second = env.boot();
    await second.engine.resume();
    await second.engine.waitForRun(runId!);
    assert.equal((await blockOf(second, runId!, "S")).output, "given «secret:KEY | upper»");
  });

  test("a secret a saved prompt filters stays redacted after a restart, in the run and in a child it starts", async () => {
    const env = restartable([
      workflow(
        "p",
        [T(), node("A", "code"), node("W", "wait", { kind: "duration", minutes: 1 }), node("S", "workflow", { workflowId: "c" })],
        [edge("T", "A"), edge("A", "W"), edge("W", "S")]
      ),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    await env.shared.secrets.set("KEY", "s3cret-key", "p");
    const said: NodeResult = { status: "succeeded", output: "used S3CRET-KEY" };
    const code = scripted("code", {
      A: (ctx) => {
        ctx.ownRedactSecrets("Use {{ secrets.KEY | upper }}");
        return said;
      },
      X: () => said
    });
    const first = env.boot({ code });
    const { runId } = await first.engine.run("p", {});
    await flush();
    assert.equal((await blockOf(first, runId!, "A")).output, "used «secret:KEY | upper»");
    await first.engine.stop();

    const second = env.boot({ code });
    await second.engine.resume();
    await env.shared.clock.advance(60_000);
    await second.engine.waitForRun(runId!);
    assert.equal(childOf(env.shared.runStore, runId!, "S").blocks.X!.output, "used «secret:KEY | upper»");
    assert.equal((await blockOf(second, runId!, "S")).output, "used «secret:KEY | upper»");
  });

  test("a child run is re-subscribed by its parent", async () => {
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" }), node("After", "code")], [edge("T", "S"), edge("S", "After")]),
      workflow("c", [T(), node("W", "wait", { kind: "duration", minutes: 1 })], [edge("T", "W")])
    ]);
    const first = env.boot({ code: scripted("code") });
    const { runId } = await first.engine.run("p", { input: "hi" });
    await flush();
    const waitingOn = (await blockOf(first, runId!, "S")).waitingOn;
    assert.equal(waitingOn?.kind, "child-run");
    await first.engine.stop();

    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    await env.shared.clock.advance(60_000);
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual((await blockOf(second, runId!, "S")).output, {
      kind: "subworkflow",
      input: { kind: "manual", input: "hi" },
      parentRunId: runId,
      parentNodeId: "S"
    });
    assert.deepEqual(code.seen, ["After"]);
  });

  test("an HTTP GET is re-issued; a POST fails interrupted", async (t) => {
    for (const method of ["GET", "POST"] as const) {
      const env = restartable([workflow("w1", [T(), node("H", "http", { method, url: "https://api.test/x" })], [edge("T", "H")])]);
      t.mock.method(globalThis, "fetch", () => new Promise<Response>(() => undefined));
      const hang = createHttpExecutor();
      const first = env.boot({ http: hang });
      const { runId } = await first.engine.run("w1", {});
      await flush();
      assert.equal((await blockOf(first, runId!, "H")).waitingOn?.kind, "http");
      await first.engine.stop();

      const calls: string[] = [];
      t.mock.method(globalThis, "fetch", async (input: RequestInfo | URL) => {
        calls.push(String(input));
        return new Response(JSON.stringify({ ok: 1 }), { status: 200, headers: { "content-type": "application/json" } });
      });
      const answer = createHttpExecutor();
      const second = env.boot({ http: answer });
      await second.engine.resume();
      const result = await second.engine.waitForRun(runId!);
      if (method === "GET") {
        assert.equal(result.status, "succeeded");
        assert.deepEqual(calls, ["https://api.test/x"]);
        assert.deepEqual(((await blockOf(second, runId!, "H")).output as { body: unknown }).body, { ok: 1 });
      } else {
        assert.equal(result.status, "failed");
        assert.deepEqual(calls, []);
        assert.equal((await blockOf(second, runId!, "H")).error?.kind, "interrupted");
      }
    }
  });

  test("a block running without a WaitingOn: a pure block re-runs as the same attempt", async () => {
    const env = restartable([
      workflow(
        "w1",
        [T(), node("A", "code"), node("If", "if", { combine: "all", rules: [{ left: "{{ input }}", op: "exists" }] }), node("B", "code")],
        [edge("T", "A"), edge("A", "If"), edge("If", "B", "true")]
      )
    ]);
    const first = env.boot({ code: scripted("code") });
    const { runId } = await first.engine.run("w1", {});
    await first.engine.waitForRun(runId!);
    await first.engine.stop();
    // Rewind the record to "If was running when the daemon died".
    const saved = (await env.shared.runStore.load(runId!))!;
    saved.status = "running";
    delete saved.endedAt;
    for (const id of ["If", "B"]) {
      const block = saved.blocks[id]!;
      block.status = id === "If" ? "running" : "pending";
      delete block.output;
      delete block.handle;
      delete block.endedAt;
    }
    await env.shared.runStore.save(saved);

    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    const run = (await second.runStore.load(runId!))!;
    assert.equal(result.status, "succeeded");
    assert.equal(run.blocks.If!.attempt, 1, "the same attempt");
    assert.equal(run.blocks.If!.handle, "true");
    assert.deepEqual(code.seen, ["B"], "A was not re-run");
  });

  test("the engine stopping while a block persists its wait state: the run is not failed, and resumes after the restart", async () => {
    const runStore = new HeldRunStore();
    const env = restartable([workflow("w1", [T(), node("W", "wait", { kind: "duration", minutes: 10 }), node("B", "code")], [edge("T", "W"), edge("W", "B")])]);
    const shared = { ...env.shared, runStore };
    // A Wait block already running when the stop begins, whose first act — persisting its timer —
    // lands in the stop window (and is refused there with EngineStoppedError).
    let persist!: () => void;
    const persisting = new Promise<void>((resolve) => {
      persist = resolve;
    });
    let refused: unknown = null;
    const wait = {
      type: "wait" as const,
      async execute(ctx: NodeExecutionContext<"wait">): Promise<NodeResult> {
        await persisting;
        try {
          await ctx.setWaitingOn({ kind: "timer", until: "2026-09-28T10:10:00.000Z", purpose: "wait" });
        } catch (error) {
          refused = error;
          throw error;
        }
        return { status: "succeeded", output: null };
      }
    };
    const first = createHarness({ ...shared, executors: { wait } as NodeExecutorRegistry });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    assert.equal((await runStore.load(runId!))!.blocks.W!.status, "running", "W is running");
    runStore.hold();
    const stopping = first.engine.stop();
    persist();
    await flush();
    await flush();
    runStore.release();
    await stopping;
    assert.equal((refused as Error | null)?.name, "EngineStoppedError");
    const saved = (await runStore.load(runId!))!;
    assert.equal(saved.status, "running", "not failed");
    assert.equal(saved.blocks.W!.status, "running", "an engine stop is no block failure: W resumes");
    assert.equal(saved.blocks.B!.status, "pending", "the walk did not go past W");

    const code = scripted("code");
    const second = createHarness({ ...shared, executors: { code } });
    await second.engine.resume();
    await flush();
    await env.shared.clock.advance(10 * 60_000);
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(code.seen, ["B"]);
  });

  test("a block reached while the engine stops never starts: it stays pending and runs after the restart (not interrupted)", async () => {
    const runStore = new HeldRunStore();
    const env = restartable([workflow("w1", [T(), node("A", "shell"), node("B", "code")], [edge("T", "A"), edge("A", "B")])]);
    const shared = { ...env.shared, runStore };
    const gate = controlledExecutor("shell");
    // B uses the real Code executor (its first act is persisting a WaitingOn), and has no retries.
    const first = createHarness({ ...shared, executors: { shell: gate } });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    runStore.hold();
    const stopping = first.engine.stop();
    gate.calls[0]!.resolve({ status: "succeeded", output: null });
    await flush();
    await flush();
    runStore.release();
    await stopping;
    const saved = (await runStore.load(runId!))!;
    assert.equal(saved.blocks.A!.status, "succeeded");
    assert.notEqual(saved.blocks.B!.status, "running", "never marked running");
    assert.equal(saved.blocks.B!.attempt, 0, "no attempt started");

    const code = scripted("code");
    const second = createHarness({ ...shared, executors: { code } });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    const run = (await runStore.load(runId!))!;
    assert.equal(result.status, "succeeded");
    assert.equal(run.blocks.B!.status, "succeeded", "not interrupted");
    assert.deepEqual(code.seen, ["B"]);
  });

  test("a Run workflow block whose child the stopping engine refused (ENGINE_UNAVAILABLE) is no validation failure: it runs again after the restart", async () => {
    // Projects whose branch read can be held: the block is marked running, then the stop begins
    // before it asks for its child.
    class HeldProjects extends FakeProjects {
      private held: Promise<void> | null = null;
      private releaseHeld: (() => void) | null = null;
      hold(): void {
        this.held = new Promise((resolve) => {
          this.releaseHeld = resolve;
        });
      }
      release(): void {
        this.releaseHeld?.();
        this.held = null;
      }
      override async currentBranch(): Promise<string | undefined> {
        if (this.held) await this.held;
        return super.currentBranch();
      }
    }
    const runStore = new HeldRunStore();
    const projects = new HeldProjects();
    const env = restartable([
      workflow("p", [T(), node("A", "shell"), node("S", "workflow", { workflowId: "c" })], [edge("T", "A"), edge("A", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const shared = { ...env.shared, runStore, projects };
    const gate = controlledExecutor("shell");
    const first = createHarness({ ...shared, executors: { shell: gate, code: scripted("code") } });
    const { runId } = await first.engine.run("p", {});
    await flush();
    projects.hold();
    gate.calls[0]!.resolve({ status: "succeeded", output: null });
    await flush();
    assert.equal((await runStore.load(runId!))!.blocks.S!.status, "running", "S is marked running, waiting on its branch read");
    runStore.hold();
    const stopping = first.engine.stop();
    projects.release();
    await flush();
    await flush();
    runStore.release();
    await stopping;
    const saved = (await runStore.load(runId!))!;
    assert.equal(saved.status, "running", "not failed");
    assert.equal(saved.blocks.S!.status, "running");
    assert.equal(saved.blocks.S!.error, undefined, "no validation failure");
    assert.equal([...runStore.runs.values()].filter((run) => run.workflowId === "c").length, 0, "no child was started");

    const code = scripted("code");
    const second = createHarness({ ...shared, executors: { code } });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(code.seen, ["X"], "the child ran once, after the restart");
    assert.equal([...runStore.runs.values()].filter((run) => run.workflowId === "c").length, 1);
  });

  test("a Run workflow block found running without its WaitingOn adopts the child it did start (never a second one)", async () => {
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const first = env.boot({ code: scripted("code") });
    const { runId } = await first.engine.run("p", {});
    await first.engine.waitForRun(runId!);
    await first.engine.stop();
    // Rewind the parent to "S launched its child but died before recording it".
    await cutOff(env.shared.runStore, runId!, "S");
    await reopen(env.shared.runStore, runId!);
    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(code.seen, [], "the finished child was adopted, not run again");
    assert.equal([...env.shared.runStore.runs.values()].filter((run) => run.workflowId === "c").length, 1);
  });

  test("a Run workflow block's child is bound to its attempt: attempt 2, cut off before its launch, runs its own child — never adopts attempt 1's", async () => {
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" }, { retry: { maxTries: 2, delaySeconds: 30 } })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const first = env.boot({ code: scripted("code", { X: () => ({ status: "failed", error: { kind: "exception", message: "attempt 1 fails" } }) }) });
    const { runId } = await first.engine.run("p", {});
    await flush();
    await flush();
    const childRuns = () => [...env.shared.runStore.runs.values()].filter((run) => run.workflowId === "c");
    assert.equal(childRuns().length, 1);
    assert.equal(childRuns()[0]!.status, "failed", "attempt 1's child failed");
    assert.equal(childRuns()[0]!.parentAttempt, 1);
    await first.engine.stop();
    // Rewind the parent to "attempt 2 was marked running, then the daemon died before its launch".
    const saved = (await env.shared.runStore.load(runId!))!;
    const s = saved.blocks.S!;
    s.status = "running";
    s.attempt = 2;
    delete s.waitingOn;
    delete s.waitingUntil;
    delete s.error;
    await env.shared.runStore.save(saved);
    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(code.seen, ["X"], "attempt 2 ran its own child");
    assert.deepEqual(childRuns().map((run) => [run.parentAttempt, run.status]).sort(), [[1, "failed"], [2, "succeeded"]]);
    assert.notEqual(childRuns()[0]!.id, childRuns()[1]!.id, "each attempt owns a distinct child");
  });

  test("a child recorded by an older build (no binding) is still adopted when it was queued since the attempt started", async () => {
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const first = env.boot({ code: scripted("code") });
    const { runId } = await first.engine.run("p", {});
    await first.engine.waitForRun(runId!);
    await first.engine.stop();
    makeLegacy(env.shared.runStore, runId!, "S");
    await cutOff(env.shared.runStore, runId!, "S");
    await reopen(env.shared.runStore, runId!);
    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    assert.equal((await second.engine.waitForRun(runId!)).status, "succeeded");
    assert.deepEqual(code.seen, [], "adopted, not run again");
    assert.equal([...env.shared.runStore.runs.values()].filter((run) => run.workflowId === "c").length, 1);
  });

  test("whether the attempt started a child cannot be read: the block is interrupted, never re-run — even with retries left", async () => {
    const runStore = new InMemoryRunStore();
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" }, { retry: { maxTries: 3, delaySeconds: 0 } })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const shared = { ...env.shared, runStore };
    const first = createHarness({ ...shared, executors: { code: scripted("code") } });
    const { runId } = await first.engine.run("p", {});
    await first.engine.waitForRun(runId!);
    await first.engine.stop();
    await cutOff(runStore, runId!, "S");
    await reopen(runStore, runId!);
    runStore.exists = async () => {
      throw new Error("EIO");
    };
    const code = scripted("code");
    const second = createHarness({ ...shared, executors: { code } });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    const run = (await runStore.load(runId!))!;
    assert.equal(result.status, "failed");
    assert.equal(run.blocks.S!.status, "failed");
    assert.equal(run.blocks.S!.error?.kind, "interrupted");
    assert.deepEqual(code.seen, [], "no second child");
    assert.equal([...runStore.runs.values()].filter((r) => r.workflowId === "c").length, 1);
  });

  test("a failed child lookup fails the run only after its children are linked: a sibling block's live child is cancelled with it", async () => {
    const runStore = new InMemoryRunStore();
    const env = restartable([
      workflow("p", [T(), node("S1", "workflow", { workflowId: "c1" }), node("S2", "workflow", { workflowId: "c2" })], [edge("T", "S1"), edge("T", "S2")]),
      workflow("c1", [T(), node("X", "code")], [edge("T", "X")]),
      workflow("c2", [T(), node("W", "wait", { kind: "duration", minutes: 60 })], [edge("T", "W")])
    ]);
    const shared = { ...env.shared, runStore };
    const first = createHarness({ ...shared, executors: { code: scripted("code") } });
    const { runId } = await first.engine.run("p", {});
    await flush();
    await flush();
    const c2Run = childOf(runStore, runId!, "S2").id;
    assert.equal((await runStore.load(c2Run))!.status, "running", "S2's child waits on its timer");
    await first.engine.stop();
    // S1 cut off as "running, child unrecorded"; its lookup will fail.
    await cutOff(runStore, runId!, "S1");
    const unreadable = childOf(runStore, runId!, "S1").id;
    const { exists } = runStore;
    runStore.exists = async (id) => {
      if (id === unreadable) throw new Error("EIO");
      return exists.call(runStore, id);
    };
    const second = createHarness({ ...shared, executors: { code: scripted("code") } });
    await second.engine.resume();
    assert.equal((await second.engine.waitForRun(runId!)).status, "failed");
    await flush();
    await flush();
    assert.equal((await second.engine.getRun(c2Run))!.status, "cancelled", "the sibling's child is not left running");
  });

  test("a run cancelled before the resume walks it stops the process it left running", async () => {
    const env = restartable([
      workflow("p", [T(), node("S1", "workflow", { workflowId: "c1" }), node("S2", "workflow", { workflowId: "c2" })], [edge("T", "S1"), edge("T", "S2")]),
      workflow("c1", [T()], []),
      workflow("c2", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const { runStore, sandbox } = env.shared;
    const first = env.boot();
    const { runId } = await first.engine.run("p", {});
    await flush();
    await flush();
    const { pid } = sandbox.last().handle;
    const child = childOf(runStore, runId!, "S2").id;
    await first.engine.stop();
    // The lookup of S1's child fails: the parent ends, and cancels S2's child, before either is walked.
    await cutOff(runStore, runId!, "S1");
    runStore.exists = async () => {
      throw new Error("EIO");
    };
    const second = env.boot();
    await second.engine.resume();
    await second.engine.waitForRun(child);
    assert.deepEqual(sandbox.killed, [pid]);
    assert.equal((await runStore.load(child))!.status, "cancelled");
  });

  test("runChild cannot tell whether the attempt's child exists: the block fails interrupted, never retried, no child started", async () => {
    const runStore = new InMemoryRunStore();
    runStore.exists = async () => {
      throw new Error("EIO");
    };
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" }, { retry: { maxTries: 3, delaySeconds: 0 } })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const code = scripted("code");
    const h = createHarness({ ...env.shared, runStore, executors: { code } });
    const { runId } = await h.engine.run("p", {});
    assert.equal((await h.engine.waitForRun(runId!)).status, "failed");
    const run = (await runStore.load(runId!))!;
    assert.equal(run.blocks.S!.error?.kind, "interrupted", "not a (retryable) validation failure");
    assert.equal(run.blocks.S!.attempt, 1, "never retried");
    assert.deepEqual(code.seen, []);
    assert.equal([...runStore.runs.values()].filter((r) => r.workflowId === "c").length, 0);
  });

  test("an older build's child listed but unreadable is no definite absence: the block is interrupted, not re-run", async () => {
    class UnreadableStore extends InMemoryRunStore {
      unreadable: string | null = null;
      override async load(runId: string) {
        return runId === this.unreadable ? null : super.load(runId);
      }
    }
    const runStore = new UnreadableStore();
    const env = restartable([
      workflow("p", [T(), node("S", "workflow", { workflowId: "c" }, { retry: { maxTries: 3, delaySeconds: 0 } })], [edge("T", "S")]),
      workflow("c", [T(), node("X", "code")], [edge("T", "X")])
    ]);
    const shared = { ...env.shared, runStore };
    const first = createHarness({ ...shared, executors: { code: scripted("code") } });
    const { runId } = await first.engine.run("p", {});
    await first.engine.waitForRun(runId!);
    await first.engine.stop();
    makeLegacy(runStore, runId!, "S");
    await cutOff(runStore, runId!, "S");
    await reopen(runStore, runId!);
    runStore.unreadable = "legacy-child";
    const code = scripted("code");
    const second = createHarness({ ...shared, executors: { code } });
    await second.engine.resume();
    assert.equal((await second.engine.waitForRun(runId!)).status, "failed");
    assert.equal((await runStore.load(runId!))!.blocks.S!.error?.kind, "interrupted");
    assert.deepEqual(code.seen, [], "no second child");
  });

  test("a side-effecting block running without a WaitingOn is interrupted (no retry)", async () => {
    const env = restartable([workflow("w1", [T(), node("A", "code"), node("B", "code")], [edge("T", "A"), edge("A", "B", "error")])]);
    const first = env.boot({ code: controlledExecutor("code") });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    await first.engine.stop();
    const code = scripted("code");
    const second = env.boot({ code });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    const run = (await second.runStore.load(runId!))!;
    assert.equal(run.blocks.A!.error?.kind, "interrupted");
    assert.equal(run.blocks.A!.status, "failed");
    assert.deepEqual(code.seen, ["B"], "the failure edge still routes");
    assert.equal(result.status, "succeeded");
  });

  test("queued runs start after a restart; a run whose definition cannot be read is marked interrupted", async () => {
    const env = restartable(["a", "b", "c", "d", "queued"].map((id) => workflow(id, [T(), node("A", "code")], [edge("T", "A")])));
    const blocker = controlledExecutor("code");
    const first = createHarness({ ...env.shared, executors: { code: blocker } });
    const a = await first.engine.run("a", {});
    for (const id of ["b", "c", "d"]) await first.engine.run(id, {});
    const b = await first.engine.run("queued", {});
    await flush();
    assert.equal((await env.shared.runStore.load(b.runId!))!.status, "queued");
    await first.engine.stop();
    // A broken record beside them.
    await env.shared.runStore.create({ ...(await env.shared.runStore.load(b.runId!))!, id: "broken", definition: null as never });

    const code = scripted("code");
    const second = createHarness({ ...env.shared, executors: { code } });
    await second.engine.resume();
    await flush();
    const resultA = await second.engine.waitForRun(a.runId!);
    const resultB = await second.engine.waitForRun(b.runId!);
    assert.equal(resultA.status, "failed", "A's code block was cut by the restart (no retry)");
    assert.equal(resultB.status, "succeeded");
    assert.equal((await env.shared.runStore.load("broken"))!.status, "interrupted");
  });

  test("stop() persists the last state and writes nothing after", async () => {
    const code = controlledExecutor("code");
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")])], executors: { code } });
    const { runId } = await h.engine.run("w1", {});
    await flush();
    code.calls[0]!.ctx.update({ activity: "last words" });
    await h.engine.stop();
    const handover = (await h.runStore.load(runId!))!;
    assert.equal(handover.status, "running");
    assert.equal(handover.blocks.A!.activity, "last words");
    handover.blocks.A!.activity = "successor owns the run";
    await h.runStore.save(handover);
    const eventsAfterStop = h.events.length;
    code.calls[0]!.resolve({ status: "succeeded", output: 1 } as NodeResult);
    await flush();
    assert.equal(h.events.length, eventsAfterStop);
    const saved = (await h.runStore.load(runId!))!;
    assert.equal(saved.status, "running");
    assert.equal(saved.blocks.A!.activity, "successor owns the run");
    await assert.rejects(h.engine.run("w1", {}), /stopping/);
  });
});
