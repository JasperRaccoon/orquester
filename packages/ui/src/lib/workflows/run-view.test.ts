import assert from "node:assert/strict";
import { describe, it } from "node:test";

import type { AgentHop, WorkflowBlockRun, WorkflowNode, WorkflowRunSummary } from "@orquester/api";

import {
  blockErrorKindHint,
  blockErrorKindLabel,
  blockInput,
  blockReportView,
  defaultSelectedStep,
  filterRuns,
  mergeRunPages,
  retryFromFailedRequest,
  retryRunRequest,
  runActions,
  runFilterCounts,
  agentLiveLine,
  runOutcomeText,
  runTimeline
} from "./run-view.ts";

import { pickBlockId, pickRunId } from "./runs-mode.ts";

// Local time, Mon 28 Sep 2026 14:30 — every clock below is built in local time too.
const NOW = new Date(2026, 8, 28, 14, 30, 0).getTime();
const at = (hours: number, minutes: number, seconds = 0, day = 28): string =>
  new Date(2026, 8, day, hours, minutes, seconds).toISOString();

function node(id: string, type: WorkflowNode["type"], extra: Record<string, unknown> = {}): WorkflowNode {
  return { id, name: id, type, position: { x: 0, y: 0 }, config: {}, ...extra } as unknown as WorkflowNode;
}

function edge(source: string, target: string, sourceHandle = "success") {
  return { id: `${source}-${sourceHandle}-${target}`, source, target, sourceHandle };
}

function block(nodeId: string, overrides: Partial<WorkflowBlockRun> = {}): WorkflowBlockRun {
  return { nodeId, name: nodeId, type: "code", status: "succeeded", attempt: 1, ...overrides };
}

function summary(overrides: Partial<WorkflowRunSummary> = {}): WorkflowRunSummary {
  return {
    id: "run-1",
    workflowId: "wf",
    workflowName: "Nightly",
    status: "succeeded",
    trigger: { kind: "manual" },
    test: false,
    queuedAt: at(14, 0),
    startedAt: at(14, 0),
    endedAt: at(14, 3, 12),
    durationMs: 192_000,
    ...overrides
  };
}

const hop = (overrides: Partial<AgentHop>): AgentHop => ({
  agent: "claude",
  model: "opus",
  accountId: "acc-1",
  sessionId: "s1",
  startedAt: at(14, 0),
  via: "initial",
  ...overrides
});

describe("the timeline", () => {
  // Manual → Build → IF(ok) ─true→ Deploy ─→ Notify
  //                        └false→ Alert ──→ Notify (a join)
  const workflow = {
    nodes: [
      node("Start", "trigger.manual"),
      node("Build", "shell"),
      node("Ok", "if"),
      node("Deploy", "agent", { position: { x: 0, y: 0 } }),
      node("Alert", "http", { position: { x: 0, y: 100 } }),
      node("Notify", "code"),
      node("Sticky", "note")
    ],
    edges: [
      edge("Start", "Build"),
      edge("Build", "Ok"),
      edge("Ok", "Deploy", "true"),
      edge("Ok", "Alert", "false"),
      edge("Deploy", "Notify"),
      edge("Alert", "Notify")
    ]
  };

  it("preserves failed block details and distinguishes unreached steps in a finished run", () => {
    const blocks = {
      Start: block("Start", { type: "trigger.manual", startedAt: at(14, 0), endedAt: at(14, 0) }),
      Build: block("Build", { type: "shell", startedAt: at(14, 0), endedAt: at(14, 1), attempt: 2 }),
      Ok: block("Ok", { type: "if", handle: "false", startedAt: at(14, 1), endedAt: at(14, 1) }),
      Deploy: block("Deploy", { type: "agent", status: "skipped" }),
      Alert: block("Alert", {
        type: "http",
        status: "failed",
        handle: "error",
        error: { kind: "http_status", message: "503 Service Unavailable" },
        startedAt: at(14, 1),
        endedAt: at(14, 1, 2)
      })
    };
    const items = runTimeline({ status: "failed", blocks }, workflow, NOW);
    const byId = (id: string) => items.find((item) => item.kind === "step" && item.nodeId === id)!;
    assert.equal(byId("Build").attempt, 2);
    assert.equal(byId("Build").durationMs, 60_000);
    assert.equal(byId("Alert").error, "503 Service Unavailable");
    assert.equal(byId("Alert").errorKind, "http_status");
    // Never reached before the run ended.
    assert.equal(byId("Notify").notReached, true);
    assert.equal(byId("Notify").status, "skipped");
    assert.equal(defaultSelectedStep(items), "Alert");
    assert.equal(pickBlockId(items, "Deploy"), "Deploy", "keep a picked skipped block");
    assert.equal(pickBlockId(items, "gone"), "Alert", "otherwise select the failed block");
  });

  it("shows a working agent's account, hops and activity", () => {
    const blocks = {
      Start: block("Start"),
      Build: block("Build"),
      Ok: block("Ok", { handle: "true" }),
      Deploy: block("Deploy", {
        type: "agent",
        status: "running",
        startedAt: at(14, 18),
        activity: "Editing src/app.ts",
        sessionId: "s2",
        hops: [
          hop({ accountLabel: "a", reason: "usage_limit", endedAt: at(14, 20) }),
          hop({ accountLabel: "b", via: "switched", sessionId: "s2" })
        ]
      })
    };
    const items = runTimeline({ status: "running", blocks }, workflow, NOW);
    const deploy = items.find((item) => item.nodeId === "Deploy" && item.kind === "step")!;
    assert.equal(deploy.account, "claude/b");
    assert.equal(deploy.hopCount, 1);
    assert.equal(deploy.liveLine, "Editing src/app.ts");
    assert.equal(deploy.durationMs, 12 * 60_000);
    assert.equal(defaultSelectedStep(items), "Deploy");
    // Still-pending blocks of a live run are pending, not "not reached".
    const notify = items.find((item) => item.nodeId === "Notify" && item.kind === "step")!;
    assert.equal(notify.status, "pending");
    assert.equal(notify.notReached, false);
  });

  it("the hops of an agent block whose loop reached its limit end in the decision, not in a reset", () => {
    const waiting = (overrides: Partial<WorkflowBlockRun>) => {
      const hops = [hop({ accountLabel: "a", reason: "usage_limit" }), hop({ accountLabel: "b", via: "switched" })];
      const blocks = { Deploy: block("Deploy", { type: "agent", status: "waiting", hops, ...overrides }) };
      return runTimeline({ status: "running", blocks }, workflow, NOW).find((item) => item.nodeId === "Deploy")!.hopsSummary;
    };
    assert.equal(waiting({ gateId: "g1" }), "claude/a → usage limit → claude/b → needs your decision");
    assert.equal(waiting({}), "claude/a → usage limit → claude/b → waiting for a reset");
  });

  it("builds a block's input from its live upstreams", () => {
    const blocks = {
      Start: block("Start", { output: { kind: "manual", input: { ticket: "APP-1" } } }),
      Build: block("Build", { output: { stdout: "ok", exitCode: 0 } }),
      Ok: block("Ok", { handle: "true", output: { stdout: "ok" } }),
      Deploy: block("Deploy", { output: { text: "done" } }),
      Alert: block("Alert", { status: "skipped" })
    };
    const run = {
      status: "running" as const,
      blocks,
      triggerPayload: { kind: "manual" as const, input: { ticket: "APP-1" } }
    };
    assert.deepEqual(blockInput(run, workflow, "Start"), {
      kind: "trigger",
      value: { kind: "manual", input: { ticket: "APP-1" } },
      truncated: false,
      from: []
    });
    assert.deepEqual(blockInput(run, workflow, "Build").value, { kind: "manual", input: { ticket: "APP-1" } });
    // Only the edge the IF took is live.
    assert.equal(blockInput(run, workflow, "Deploy").kind, "single");
    assert.equal(blockInput(run, workflow, "Alert").kind, "none");
    // Notify: Deploy's output arrived, Alert was skipped.
    const notify = blockInput(run, workflow, "Notify");
    assert.equal(notify.kind, "single");
    assert.deepEqual(notify.value, { text: "done" });
  });

  it("merges several live inputs by name", () => {
    const wf = {
      nodes: [node("T", "trigger.manual"), node("A", "code"), node("B", "code"), node("M", "merge")],
      edges: [edge("T", "A"), edge("T", "B"), edge("A", "M"), edge("B", "M")]
    };
    const blocks = { T: block("T"), A: block("A", { output: 1 }), B: block("B", { output: 2, outputTruncated: true }) };
    const input = blockInput({ blocks }, wf, "M");
    assert.equal(input.kind, "merge");
    assert.deepEqual(input.value, { A: 1, B: 2 });
    assert.equal(input.truncated, true);
  });

  it("a loop edge is neither order, outline nor input", () => {
    // Start → Fix → Check(if) ─true→ Done; false loops back to Fix.
    const wf = {
      nodes: [node("Start", "trigger.manual"), node("Fix", "agent"), node("Check", "if"), node("Done", "code")],
      edges: [
        edge("Start", "Fix"),
        edge("Fix", "Check"),
        edge("Check", "Done", "true"),
        { ...edge("Check", "Fix", "false"), loop: { maxLoops: 2, session: "continue" as const } }
      ]
    };
    const blocks = {
      Start: block("Start", { output: { kind: "manual", input: {} } }),
      Fix: block("Fix", { status: "running", pass: 2 }),
      Check: block("Check", { status: "pending", pass: 2, passes: [{ pass: 1, status: "succeeded", attempt: 1, handle: "false", output: false }] })
    };
    const items = runTimeline({ status: "running", blocks }, wf, NOW);
    assert.deepEqual(
      items.map((item) => [item.kind, item.nodeId]),
      [
        ["step", "Start"],
        ["step", "Fix"],
        ["step", "Check"],
        ["step", "Done"]
      ],
      "no 'continues at Fix' row"
    );
    const input = blockInput({ blocks: { ...blocks, Check: block("Check", { handle: "false", output: "feedback" }) } }, wf, "Fix");
    assert.deepEqual(input.from.map((source) => source.name), ["Start"], "the loop's source is no input of its target");
  });
});

describe("actions", () => {
  it("offers what makes sense now", () => {
    assert.deepEqual(runActions(summary({ status: "running" }), {}), {
      cancel: true,
      retry: false,
      retryFromFailed: false,
      deleteTempProject: false
    });
    const failed = summary({ status: "failed", tempProject: { path: "/w/tmp/x", deleted: false } });
    assert.deepEqual(runActions(failed, { a: block("a", { status: "failed" }) }), {
      cancel: false,
      retry: true,
      retryFromFailed: true,
      deleteTempProject: true
    });
    assert.equal(runActions(failed, { a: block("a") }).retryFromFailed, false);
    assert.equal(runActions(summary({ tempProject: { path: "/x", deleted: true } }), {}).deleteTempProject, false);
  });

  it("retries with the same input, or from the same event", () => {
    const manual = summary({ trigger: { kind: "manual", nodeId: "Start" } });
    assert.deepEqual(retryRunRequest(manual, { kind: "manual", input: { ticket: "APP-1" } }), {
      input: { ticket: "APP-1" }
    });
    const git = summary({ trigger: { kind: "git", nodeId: "OnTag" }, test: true });
    assert.deepEqual(
      retryRunRequest(git, {
        kind: "git",
        event: "tag",
        repo: { url: "u", name: "n" },
        ref: "refs/tags/v1",
        sha: "abc"
      }),
      { test: true, retryOf: "run-1", fromNodeId: "OnTag" }
    );
    assert.deepEqual(retryRunRequest(manual, null), {});
    // Not loaded yet (undefined): never an empty request.
    assert.deepEqual(retryRunRequest({ ...manual, trigger: { kind: "manual", nodeId: "t" } }, undefined), { retryOf: manual.id, fromNodeId: "t" });
    assert.equal(retryRunRequest({ ...manual, trigger: { kind: "manual" } }, undefined), null);
    assert.deepEqual(retryFromFailedRequest(manual), { retryOf: "run-1" });
    assert.deepEqual(retryFromFailedRequest(git), { retryOf: "run-1", test: true });
  });
});

describe("the runs list", () => {
  const runs = [
    summary({ id: "a", status: "running" }),
    summary({ id: "b", status: "failed" }),
    summary({ id: "c", status: "interrupted" }),
    summary({ id: "d", status: "stopped" }),
    summary({ id: "e", status: "skipped", skipReason: "overlap" })
  ];

  it("filters by status and counts each filter", () => {
    assert.deepEqual(
      filterRuns(runs, "failed").map((run) => run.id),
      ["b", "c"]
    );
    assert.deepEqual(
      filterRuns(runs, "succeeded").map((run) => run.id),
      ["d"]
    );
    assert.deepEqual(
      filterRuns(runs, "active").map((run) => run.id),
      ["a"]
    );
    assert.deepEqual(runFilterCounts(runs), { all: 5, active: 1, succeeded: 1, failed: 2, cancelled: 0, skipped: 1 });
  });

  it("merges the live page with older pages, the live copy winning, newest first", () => {
    const live = [summary({ id: "new", startedAt: at(14, 20), status: "running" })];
    const older = [
      summary({ id: "old", startedAt: at(13, 0) }),
      summary({ id: "new", startedAt: at(14, 20), status: "queued" }),
      summary({ id: "mid", startedAt: at(13, 30), status: "running" })
    ];
    const known = (id: string) =>
      id === "mid" ? summary({ id: "mid", startedAt: at(13, 30), status: "failed" }) : undefined;
    const merged = mergeRunPages(live, older, known);
    assert.deepEqual(
      merged.map((run) => [run.id, run.status]),
      [
        ["new", "running"],
        ["mid", "failed"],
        ["old", "succeeded"]
      ]
    );
  });
});

describe("runs mode", () => {
  it("shows the run asked for, else the newest live one, else the newest", () => {
    const runs = [
      { id: "r3", status: "succeeded" as const },
      { id: "r2", status: "running" as const },
      { id: "r1", status: "failed" as const }
    ];
    assert.equal(pickRunId("old", runs), "old", "an older run than the page holds");
    assert.equal(pickRunId(null, runs), "r2");
    assert.equal(pickRunId(null, [runs[0]!, runs[2]!]), "r3");
    assert.equal(pickRunId(undefined, []), null);
  });
});

describe("agent outcomes in the run view", () => {
  const review = node("r", "agent", {
    config: { outcomes: [{ id: "approved", label: "Approved" }, { id: "changes_requested" }], outputs: [{ name: "pr_url", type: "string" }, { name: "count", type: "number" }] }
  });
  const report = { outcome: "approved", summary: "Fixed  the\nnits.", outputs: { count: 2, pr_url: "https://x/1" }, sessionId: "s1", reportedAt: at(14, 2) };

  it("the details show the outcome's label, the summary and the outputs in declared order", () => {
    const view = blockReportView(review, block("r", { type: "agent", handle: "outcome:approved", report }));
    assert.deepEqual(view, {
      outcome: "Approved",
      summary: "Fixed  the\nnits.",
      outputs: [{ name: "pr_url", value: "https://x/1" }, { name: "count", value: 2 }],
      provisional: false
    });
    assert.equal(blockReportView(review, block("r", { type: "agent", status: "running", report }))!.provisional, true);
    assert.equal(blockReportView(review, block("r", { type: "agent" })), null);
  });

  it("the timeline names the outcome taken, with the summary on one line", () => {
    const wf = { nodes: [node("t", "trigger.manual"), review, node("s", "stop")], edges: [edge("t", "r"), edge("r", "s", "outcome:approved")] };
    const items = runTimeline({ status: "succeeded", blocks: { t: block("t"), r: block("r", { type: "agent", handle: "outcome:approved", report }) } }, wf, NOW);
    const item = items.find((entry) => entry.nodeId === "r")!;
    assert.equal(item.finishedOn, "Approved");
    assert.equal(item.reportSummary, "Fixed the nits.");
  });

  it("no_report reads as what happened", () => {
    assert.equal(blockErrorKindLabel("no_report"), "No result reported");
    assert.match(blockErrorKindHint("no_report")!, /once more after a reminder/);
    assert.equal(blockErrorKindHint("timeout"), null);
  });
});

describe("a run held back by a gate", () => {
  it("says why it was skipped or is queued", () => {
    const detail = "previous run is waiting on gate “Deploy?”";
    assert.equal(runOutcomeText(summary({ status: "skipped", skipReason: "overlap", skipDetail: detail }), NOW), `Skipped — ${detail}`);
    assert.equal(runOutcomeText(summary({ status: "queued", skipDetail: detail }), NOW), `Queued — ${detail}`);
    assert.equal(runOutcomeText(summary({ status: "skipped", skipReason: "overlap" }), NOW), "Skipped — the previous run was still going");
  });
});

describe("a block waiting on a gate", () => {
  it("says it waits on a decision, not on a reset", () => {
    assert.equal(agentLiveLine(block("Review", { type: "agent", status: "waiting", gateId: "g1" }), NOW), "Needs your decision");
    assert.equal(agentLiveLine(block("Review", { type: "agent", status: "waiting" }), NOW), "Waiting for a reset");
    const definition = { nodes: [node("T", "trigger.manual"), node("Gate", "gate")], edges: [edge("T", "Gate")] };
    const items = runTimeline(
      { status: "running", blocks: { T: block("T", { type: "trigger.manual" }), Gate: block("Gate", { type: "gate", status: "waiting", attempt: 1 }) } },
      definition,
      NOW
    );
    assert.equal(items.find((item) => item.nodeId === "Gate")?.liveLine, "Needs your decision");
  });
});
