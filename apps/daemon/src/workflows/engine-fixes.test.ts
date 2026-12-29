// Regression tests for the engine review fixes: nothing proceeds unrecorded after stop(), the
// pre-spawn marker, sub-workflow redaction, outside cancellation, temp-project durability, git
// refs, run error kinds, reserved registration and prototype-safe block ids.

import assert from "node:assert/strict";
import { describe, test } from "node:test";

import { createDeferred } from "../agent-host/orchestration/runtime-seams.ts";
import type { NodeExecutor, NodeExecutorRegistry, PersistedRun, ProjectContext } from "./contracts.ts";
import { createGateExecutor } from "./nodes/gate.ts";
import { createHttpExecutor } from "./nodes/http.ts";
import { edge, flush, node, workflow } from "./testing/fakes.ts";
import { createHarness, restartable, scripted } from "./testing/harness.ts";

const T = (id = "T") => node(id, "trigger.manual");

describe("engine fixes: nothing runs unrecorded after stop()", () => {
  test("an HTTP POST reached after stop() is not sent; the resumed run sends it exactly once", async (t) => {
    const env = restartable([workflow("w1", [T(), node("H", "http", { method: "POST", url: "https://api.test/x" })], [edge("T", "H")])]);
    const gate = createDeferred();
    const original = env.shared.projects.currentBranch.bind(env.shared.projects);
    env.shared.projects.currentBranch = async () => {
      await gate.promise;
      return original();
    };
    const calls: string[] = [];
    t.mock.method(globalThis, "fetch", async (input: RequestInfo | URL) => {
      calls.push(String(input));
      return new Response("{}", { status: 200, headers: { "content-type": "application/json" } });
    });
    const first = env.boot({ http: createHttpExecutor() });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    await first.engine.stop();
    gate.resolve();
    await flush();
    assert.deepEqual(calls, [], "the stopped engine's block never sent its POST");

    env.shared.projects.currentBranch = original;
    const second = env.boot({ http: createHttpExecutor() });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.equal(calls.length, 1, "sent once in all");
  });

  test("a runner spawned while the engine stopped is adopted from its handle, never spawned twice", async () => {
    const env = restartable([workflow("w1", [T(), node("A", "code")], [edge("T", "A")])]);
    const sandbox = env.shared.sandbox;
    const gate = createDeferred();
    const spawn = sandbox.spawn.bind(sandbox);
    sandbox.spawn = async (request) => {
      await gate.promise;
      return spawn(request);
    };
    const first = env.boot();
    const { runId } = await first.engine.run("w1", {});
    await flush();
    const marker = (await env.shared.runStore.load(runId!))!.blocks.A!.waitingOn;
    assert.equal(marker?.kind, "process");
    assert.equal((marker as { spawning?: boolean }).spawning, true, "the pre-spawn marker is on disk before the spawn");
    await first.engine.stop();
    gate.resolve();
    await flush();
    assert.equal(sandbox.processes.length, 1, "the spawn in flight completed");

    const second = env.boot();
    await second.engine.resume();
    await flush();
    assert.equal(sandbox.processes.length, 1, "adopted from handle.json, not spawned again");
    sandbox.finish(sandbox.last().handle.pid, { code: 0, signal: null, timedOut: false, stdoutBytes: 0, stderrBytes: 0, result: { ok: true, value: 7 } });
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.equal((await env.shared.runStore.load(runId!))!.blocks.A!.output, 7);
  });
});

describe("engine fixes: a run.json that cannot be written", () => {
  test("a block whose wait cannot be saved fails without starting its work", async () => {
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")])] });
    const save = h.runStore.save.bind(h.runStore);
    h.runStore.save = async (run) => {
      if (run.blocks.A?.status === "running") throw new Error("ENOSPC: no space left on device");
      return save(run);
    };
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.equal(h.sandbox.processes.length, 0, "nothing was spawned");
    const error = (await h.engine.getRun(runId!))!.blocks.A!.error;
    assert.deepEqual(error, { kind: "internal", message: "The block's progress could not be saved: ENOSPC: no space left on device" });
  });

  test("a gate whose reviewer's wait cannot be saved asks the person, and starts no reviewer", async () => {
    const decider = { kind: "agent", prompt: { kind: "text", text: "Review." }, chain: [{ agent: "claude", model: "opus" }] };
    const asked: string[] = [];
    const agent: NodeExecutor<"agent"> = {
      type: "agent",
      execute: async (ctx) => {
        await ctx.setWaitingOn({ kind: "agent", sessionId: "", commandId: "", command: "turn", baseline: null, deadlineAt: "2099-01-01T00:00:00.000Z", phase: "creating", state: {} });
        asked.push(ctx.node.id);
        return { status: "succeeded", output: {} };
      }
    };
    const h = createHarness({ workflows: [workflow("w1", [T(), node("G", "gate", { question: "Ship?", decider })], [edge("T", "G")])], executors: { gate: createGateExecutor({ agent }) } });
    const save = h.runStore.save.bind(h.runStore);
    h.runStore.save = async (run) => {
      const wait = run.blocks.G?.waitingOn;
      if (wait?.kind === "gate" && wait.agent) throw new Error("ENOSPC");
      return save(run);
    };
    const { runId } = await h.engine.run("w1", {});
    await flush();
    const [gate] = Object.values((await h.engine.getRun(runId!))!.gates!);
    assert.deepEqual(asked, [], "no reviewer was started");
    assert.equal(gate!.phase, "person");
    assert.equal(gate!.escalationReason, "Reviewer agent (claude) could not be asked: The block's progress could not be saved: ENOSPC");
    await h.engine.cancel(runId!);
  });

  test("a block whose next step cannot be saved stops the step at work", async () => {
    const stopped: unknown[] = [];
    const code: NodeExecutorRegistry["code"] = {
      type: "code",
      execute: async (ctx) => {
        const wait = (attemptDir: string) => ({ kind: "process" as const, pid: 1, starttime: 1, attemptDir, deadlineAt: "2099-01-01T00:00:00.000Z" });
        if (ctx.signal.aborted) {
          stopped.push(ctx.resumeFrom);
          return { status: "cancelled" };
        }
        await ctx.setWaitingOn(wait("one"));
        h.runStore.save = async () => {
          throw new Error("ENOSPC");
        };
        await ctx.setWaitingOn(wait("two"));
        return { status: "succeeded", output: null };
      }
    };
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")])], executors: { code } });
    const { runId } = await h.engine.run("w1", {});
    assert.equal((await h.engine.waitForRun(runId!)).status, "failed");
    assert.deepEqual(stopped, [{ kind: "process", pid: 1, starttime: 1, attemptDir: "two", deadlineAt: "2099-01-01T00:00:00.000Z" }]);
  });
});

describe("engine fixes: a resumed run that ends before its walk", () => {
  test("a run whose project is gone after a restart stops the process it left running", async () => {
    const env = restartable([workflow("w1", [T(), node("A", "code")], [edge("T", "A")])]);
    const first = env.boot();
    const { runId } = await first.engine.run("w1", {});
    await flush();
    const { pid } = env.shared.sandbox.last().handle;
    await first.engine.stop();
    env.shared.projects.existing.clear();

    const second = env.boot();
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.errorKind, "project_missing");
    assert.deepEqual(env.shared.sandbox.killed, [pid]);
    assert.equal((await env.shared.runStore.load(runId!))!.blocks.A!.status, "cancelled");
  });
});

describe("engine fixes: redaction and outcomes", () => {
  test("a parent's secret rendered into a sub-workflow's input is redacted in the child run", async () => {
    const parent = workflow("p", [T(), node("S", "workflow", { workflowId: "c", input: "{{ secrets.PARENT_TOKEN }}" })], [edge("T", "S")]);
    const child = workflow("c", [T(), node("X", "code")], [edge("T", "X")]);
    const code = scripted("code", { X: (ctx) => ({ status: "succeeded", output: { got: (ctx.expressionContext().trigger as { input: unknown }).input } }) });
    const h = createHarness({ workflows: [parent, child], executors: { code } });
    await h.secrets.set("PARENT_TOKEN", "parent-only-secret-value", "p");
    const { runId } = await h.engine.run("p", {});
    await h.engine.waitForRun(runId!);
    const run = (await h.engine.getRun(runId!))!;
    const childRun = (await h.runStore.load(run.blocks.S!.childRunId!))!;
    const text = JSON.stringify(childRun) + JSON.stringify(h.events);
    assert.ok(!text.includes("parent-only-secret-value"), "the child keeps and broadcasts no parent secret");
    assert.match(JSON.stringify(childRun.triggerPayload), /«secret:PARENT_TOKEN»/);
  });

  test("a code runner stopped from outside fails the block; the run does not succeed", async () => {
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code"), node("B", "code")], [edge("T", "A"), edge("A", "B")])] });
    const { runId } = await h.engine.run("w1", {});
    await flush();
    h.sandbox.finish(h.sandbox.last().handle.pid, { code: null, signal: "SIGTERM", timedOut: false, stdoutBytes: 0, stderrBytes: 0, cancelled: true } as never);
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    const run = (await h.engine.getRun(runId!))!;
    assert.equal(run.blocks.A!.status, "failed");
    assert.equal(run.blocks.A!.error?.kind, "interrupted");
  });

  test("a block that answers cancelled while nothing cancelled the run fails it", async () => {
    const code = scripted("code", { A: () => ({ status: "cancelled" }) });
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code"), node("B", "code")], [edge("T", "A"), edge("A", "B")])], executors: { code } });
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.deepEqual(code.seen, ["A"]);
  });

  test("a missing existing project fails the run with errorKind project_missing", async () => {
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")], { project: { kind: "existing", projectPath: "/w/ws/gone" } })] });
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.equal(result.errorKind, "project_missing");
    assert.equal(h.runStore.latestForWorkflow("w1")?.errorKind, "project_missing");
  });
});

describe("engine fixes: temporary projects", () => {
  const tempWorkflow = (source: Record<string, unknown>, nodes = [T(), node("A", "code")], edges = [edge("T", "A")]) =>
    workflow("w1", nodes, edges, { name: "Nightly", project: { kind: "temp", workspace: "ws", source } });
  const code = () => scripted("code");

  test("a restart during the creation: the pending path is on disk, removed, and made again", async () => {
    const env = restartable([tempWorkflow({ kind: "empty" })]);
    const projects = env.shared.projects;
    const gate = createDeferred();
    const create = projects.createTemp.bind(projects);
    let hold: Promise<void> | null = gate.promise;
    projects.createTemp = async (input) => {
      if (hold) await hold;
      return create(input);
    };
    const first = env.boot({ code: code() });
    const { runId } = await first.engine.run("w1", {});
    await flush();
    const pending = (await env.shared.runStore.load(runId!))!.tempProject;
    assert.deepEqual(pending, { path: "/w/ws/wf-nightly-run0001", deleted: false, pending: true });
    await first.engine.stop();
    gate.resolve();
    await flush();
    hold = null;

    const second = env.boot({ code: code() });
    await second.engine.resume();
    const result = await second.engine.waitForRun(runId!);
    assert.equal(result.status, "succeeded");
    assert.equal(projects.deleted[0], "/w/ws/wf-nightly-run0001", "the leftover went before the retry");
    assert.equal(projects.created.length, 2);
    assert.deepEqual((await env.shared.runStore.load(runId!))!.tempProject, { path: "/w/ws/wf-nightly-run0001", deleted: true });
  });

  test("a failed creation removes what it left and records nothing pending", async () => {
    const h = createHarness({ workflows: [tempWorkflow({ kind: "empty" })], executors: { code: code() } });
    h.projects.failCreate = new Error("clone failed");
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.deepEqual(h.projects.deleted, ["/w/ws/wf-nightly-run0001"]);
    assert.deepEqual((await h.runStore.load(runId!))!.tempProject, { path: "/w/ws/wf-nightly-run0001", deleted: true });
  });

  test("a project whose record cannot be saved is not created", async () => {
    const h = createHarness({ workflows: [tempWorkflow({ kind: "empty" })], executors: { code: code() } });
    const save = h.runStore.save.bind(h.runStore);
    h.runStore.save = async (run) => {
      if (run.tempProject?.pending) throw new Error("ENOSPC");
      return save(run);
    };
    const { runId } = await h.engine.run("w1", {});
    const result = await h.engine.waitForRun(runId!);
    assert.equal(result.status, "failed");
    assert.equal(result.error, "Could not create the temporary project: the run could not be saved: ENOSPC");
    assert.deepEqual(h.projects.created, []);
  });

  test("a run whose saved state cannot be read is due for the sweeper", async () => {
    const env = restartable([tempWorkflow({ kind: "empty" })]);
    await env.shared.runStore.create({
      version: 1,
      id: "broken",
      workflowId: "w1",
      workflowName: "Nightly",
      status: "running",
      trigger: { kind: "manual" },
      test: false,
      queuedAt: "2026-09-28T09:00:00.000Z",
      definition: null as never,
      triggerPayload: null,
      blocks: {},
      takenEdges: [],
      deadEdges: [],
      depth: 0,
      tempProject: { path: "/w/ws/wf-x", deleted: false }
    } as PersistedRun);
    const h = env.boot();
    await h.engine.resume();
    const run = (await env.shared.runStore.load("broken"))!;
    assert.equal(run.status, "interrupted");
    assert.ok(run.tempProject?.deleteAfter, "the sweeper will delete its project");
  });

  test("stopping during the finalize's delete leaves the project due for the sweeper", async () => {
    const h = createHarness({ workflows: [tempWorkflow({ kind: "empty" })], executors: { code: code() } });
    const gate = createDeferred();
    h.projects.deleteProject = async () => {
      await gate.promise;
    };
    const { runId } = await h.engine.run("w1", {});
    for (let i = 0; i < 5; i += 1) await flush();
    await h.engine.stop();
    gate.resolve();
    const saved = (await h.runStore.load(runId!))!;
    assert.equal(saved.status, "succeeded");
    assert.equal(saved.tempProject?.deleted, false);
    assert.ok(saved.tempProject?.deleteAfter, "deleteAfter was set before the delete was awaited");
  });

  test("a release event clones at its tag; a PR head the clone cannot resolve is retried at the PR branch", async () => {
    const release = node("G", "trigger.git", { repo: { kind: "project" }, event: { kind: "release", includePrereleases: false } });
    const h = createHarness({
      workflows: [tempWorkflow({ kind: "clone", url: "https://git.test/r.git" }, [release, node("A", "code")], [edge("G", "A")])],
      executors: { code: code() }
    });
    const fired = await h.engine.fire({
      workflowId: "w1",
      triggerNodeId: "G",
      kind: "git",
      payload: {
        kind: "git",
        event: "release",
        repo: { url: "https://git.test/r.git", name: "r" },
        ref: "refs/tags/v1.2.0",
        sha: "",
        tag: "v1.2.0",
        release: { id: "1", name: "v1.2.0", tag: "v1.2.0", body: "", url: "https://git.test/r/releases/1", prerelease: false }
      }
    });
    await h.engine.waitForRun(fired.runId!);
    assert.deepEqual(h.projects.created[0]!.source, { kind: "clone", url: "https://git.test/r.git", ref: "v1.2.0" });

    const pr = node("P", "trigger.git", { repo: { kind: "project" }, event: { kind: "pull_request", actions: ["opened"] } });
    const h2 = createHarness({
      workflows: [tempWorkflow({ kind: "clone", url: "https://git.test/r.git" }, [pr, node("A", "code")], [edge("P", "A")])],
      executors: { code: code() }
    });
    const create = h2.projects.createTemp.bind(h2.projects);
    h2.projects.createTemp = async (input): Promise<ProjectContext> => {
      if (input.source.kind === "clone" && input.source.ref === "0123456789ab") throw new Error("fatal: couldn't find remote ref");
      return create(input);
    };
    const firedPr = await h2.engine.fire({
      workflowId: "w1",
      triggerNodeId: "P",
      kind: "git",
      payload: {
        kind: "git",
        event: "pull_request",
        repo: { url: "https://git.test/r.git", name: "r" },
        ref: "refs/heads/feature/x",
        sha: "0123456789ab",
        pr: { number: 3, title: "t", body: "", url: "u", author: "a", head: "feature/x", base: "main", action: "opened", headSha: "0123456789ab" }
      }
    });
    const result = await h2.engine.waitForRun(firedPr.runId!);
    assert.equal(result.status, "succeeded");
    assert.deepEqual(h2.projects.created.map((c) => (c.source as { ref?: string }).ref), ["feature/x"]);
  });
});

describe("engine fixes: registration and block ids", () => {
  test("a run is not active until its record exists; a failed create leaves nothing active", async () => {
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")])], executors: { code: scripted("code") } });
    const gate = createDeferred();
    const create = h.runStore.create.bind(h.runStore);
    let seenDuringCreate: string[] | null = null;
    h.runStore.create = async () => {
      seenDuringCreate = h.engine.activeRunIds();
      await gate.promise;
      throw new Error("disk full");
    };
    const started = h.engine.run("w1", {});
    await flush();
    gate.resolve();
    await assert.rejects(started, /Could not record the run/);
    assert.deepEqual(seenDuringCreate, []);
    assert.deepEqual(h.engine.activeRunIds(), []);
    h.runStore.create = create;
  });

  test("a workflow deleted while its run is being recorded starts nothing, here or after a restart", async () => {
    const code = scripted("code");
    const env = restartable([workflow("w1", [T(), node("A", "code")], [edge("T", "A")])]);
    const h = env.boot({ code });
    const gate = createDeferred();
    const create = h.runStore.create.bind(h.runStore);
    h.runStore.create = async (run) => {
      await gate.promise;
      return create(run);
    };
    const started = h.engine.run("w1", {});
    await flush();
    h.store.remove("w1");
    gate.resolve();
    await assert.rejects(started, { statusCode: 404, code: "WORKFLOW_NOT_FOUND" });
    await flush();
    assert.deepEqual(code.seen, []);
    assert.deepEqual(h.engine.activeRunIds(), []);
    assert.deepEqual(await h.runStore.listUnfinished(), [], "no restart resumes it");
  });

  test("a workflow deleted while the run its retry copies is being read starts nothing", async () => {
    const h = createHarness({ workflows: [workflow("w1", [T(), node("A", "code")], [edge("T", "A")])], executors: { code: scripted("code") } });
    const { runId } = await h.engine.run("w1", {});
    await h.engine.waitForRun(runId!);
    const gate = createDeferred();
    const load = h.runStore.load.bind(h.runStore);
    h.runStore.load = async (id) => {
      await gate.promise;
      return load(id);
    };
    const started = h.engine.run("w1", { retryOf: runId! });
    await flush();
    h.store.remove("w1");
    gate.resolve();
    await assert.rejects(started, { statusCode: 404, code: "WORKFLOW_NOT_FOUND" });
    assert.equal(h.runStore.runs.size, 1);
  });

  test("a stored run naming a block `__proto__` is interrupted, never walked", async () => {
    const env = restartable([]);
    const definition = { ...workflow("w1", [T(), node("A", "code")], [edge("T", "A")]) };
    definition.nodes = [...definition.nodes, { ...definition.nodes[1]!, id: "__proto__", name: "Evil" }];
    const run = {
      version: 1,
      id: "evil",
      workflowId: "w1",
      workflowName: "w1",
      status: "running",
      trigger: { kind: "manual" },
      test: false,
      queuedAt: "2026-09-28T09:00:00.000Z",
      definition,
      triggerPayload: null,
      blocks: JSON.parse('{"__proto__": {"nodeId": "__proto__", "status": "running", "attempt": 1}}'),
      takenEdges: [],
      deadEdges: [],
      depth: 0
    } as unknown as PersistedRun;
    await env.shared.runStore.create(run);
    const h = env.boot();
    await h.engine.resume();
    assert.equal((await env.shared.runStore.load("evil"))!.status, "interrupted");
    assert.equal(({} as Record<string, unknown>).status, undefined, "Object.prototype untouched");
  });
});

describe("engine fixes: a cut text keeps no secret prefix", () => {
  test("an invalid URL quoting a long secret is redacted before it is cut", async () => {
    const secret = `S${"s".repeat(300)}`;
    for (const [expression, shown] of [["secrets.LONG", "«secret:LONG»"], ["secrets.LONG | upper", "«secret:LONG | upper»"]] as const) {
      const h = createHarness({ workflows: [workflow("w1", [T(), node("H", "http", { url: `https://exa mple/{{ ${expression} }}` })], [edge("T", "H")])] });
      await h.secrets.set("LONG", secret);
      const { runId } = await h.engine.run("w1", {});
      await h.engine.waitForRun(runId!);
      const error = (await h.engine.getRun(runId!))!.blocks.H!.error!;
      assert.equal(error.kind, "validation");
      assert.ok(!/ssssssssss/i.test(error.message), error.message);
      assert.ok(error.message.includes(shown), error.message);
    }
  });
});
