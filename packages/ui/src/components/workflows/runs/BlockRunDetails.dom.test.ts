/**
 * A block's run details, mounted: an earlier pass of a looped block shows no
 * log — the daemon keeps only the latest pass's (attempts restart with each
 * pass, so an attempt number cannot name an earlier pass's log) — while the
 * latest pass streams its own. What a picked output row copies is the value on
 * screen.
 */

import assert from "node:assert/strict";
import { afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import type { WorkflowBlockRun, WorkflowRun } from "@orquester/api";

import type { WorkflowRunEntry } from "../../../lib/workflows/store";
import { node, workflow } from "../../../lib/workflows/testing";
import { installDom } from "../../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let BlockRunDetails: typeof import("./BlockRunDetails").BlockRunDetails;

const dom = installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ BlockRunDetails } = await import("./BlockRunDetails"));
});

const T0 = "2026-11-10T10:00:00.000Z";
const definition = workflow([node("t", "trigger.manual"), node("sh", "shell", {}, { name: "Build" })]);

/** Pass 2 retried once (attempt 2); pass 1 ran once (attempt 1 of its own) — its attempt is lower, yet not its log. */
const looped: WorkflowBlockRun = {
  nodeId: "sh",
  name: "Build",
  type: "shell",
  status: "succeeded",
  attempt: 2,
  pass: 2,
  startedAt: T0,
  endedAt: T0,
  logs: { stdoutBytes: 10, stderrBytes: 0 },
  passes: [{ pass: 1, status: "succeeded", attempt: 1, startedAt: T0, endedAt: T0, logs: { stdoutBytes: 10, stderrBytes: 0 } }]
};

function entry(block: WorkflowBlockRun): WorkflowRunEntry {
  const summary = { id: "r1", workflowId: "wf-1", workflowName: "Test", status: "succeeded" as const, trigger: { kind: "manual" as const }, test: false, queuedAt: T0, startedAt: T0, endedAt: T0 };
  return {
    summary,
    detail: { ...summary, definition, triggerPayload: null, blocks: { sh: block }, takenEdges: [], deadEdges: [] } as unknown as WorkflowRun,
    blocks: { sh: block },
    takenEdges: [],
    deadEdges: [],
    error: null
  };
}

let mount: HTMLDivElement;
let root: Root;
let logReads: number[];
let outputRead: Promise<unknown>;

const api = {
  readWorkflowNodeLogWindow: (_runId: string, _nodeId: string, request: { offset?: number }) => {
    logReads.push(request.offset ?? 0);
    return new Promise(() => undefined);
  },
  getWorkflowNodeOutput: () => outputRead
} as never;

function render(initialPass?: number, block = looped, initialTab: "logs" | "output" = "logs"): void {
  act(() => {
    root.render(
      createElement(BlockRunDetails, {
        api,
        entry: entry(block),
        nodeId: "sh",
        now: Date.parse(T0),
        initialTab,
        ...(initialPass !== undefined ? { initialPass } : {})
      })
    );
  });
}

beforeEach(() => {
  mount = dom.window.document.createElement("div");
  dom.window.document.body.replaceChildren(mount);
  root = createRoot(mount);
  logReads = [];
  outputRead = Promise.resolve({ output: { text: "whole" } });
});

afterEach(() => {
  act(() => root.unmount());
});

describe("a looped block's logs", () => {
  it("an earlier pass says only the latest pass's log is kept, and reads no log", () => {
    render(1);
    assert.match(mount.textContent ?? "", /pass 1 of 2/i);
    assert.match(mount.textContent ?? "", /Only the latest pass's log is kept\./);
    assert.deepEqual(logReads, [], "the latest pass's log is never shown as pass 1's");
  });

  it("the latest pass shows its log", () => {
    render();
    assert.doesNotMatch(mount.textContent ?? "", /Only the latest pass's log/);
    assert.ok(mount.querySelector('[role="tabpanel"]')?.childElementCount, "the log viewer is there");
  });

  it("a new pass's log is read from its start, though its attempt number is the last pass's", () => {
    const { passes: _, ...single } = looped;
    render(undefined, { ...single, status: "running", attempt: 1, pass: 1 });
    assert.deepEqual(logReads, [0]);
    render(undefined, { ...looped, status: "running", attempt: 1 });
    assert.deepEqual(logReads, [0, 0]);
  });
});

describe("Load full output", () => {
  for (const failed of [false, true]) {
    it(`a late ${failed ? "failure" : "answer"} is not shown as a newer pass's`, async () => {
      let resolve!: (response: unknown) => void;
      let reject!: (error: Error) => void;
      outputRead = new Promise((done, fail) => {
        resolve = done;
        reject = fail;
      });
      const { passes: _, ...first } = { ...looped, attempt: 1, pass: 1, output: { text: "cut" }, outputTruncated: true };
      render(undefined, first, "output");
      const load = [...mount.querySelectorAll("button")].find((button) => button.textContent?.includes("Load full output"));
      assert.ok(load);
      act(() => load.click());
      render(undefined, { ...looped, attempt: 1, output: { text: "second" }, outputTruncated: true }, "output");
      await act(async () => (failed ? reject(new Error("too late")) : resolve({ output: { text: "first in full" } })));
      assert.match(mount.textContent ?? "", /second/);
      assert.doesNotMatch(mount.textContent ?? "", /first in full|too late/);
    });
  }
});

describe("a picked output row", () => {
  let copied: string[];
  const button = (text: string): HTMLButtonElement => {
    const found = [...mount.querySelectorAll("button")].find((candidate) => candidate.textContent?.includes(text));
    assert.ok(found, text);
    return found;
  };
  const click = (text: string): Promise<void> => act(async () => button(text).click());

  beforeEach(() => {
    copied = [];
    Object.defineProperty(dom.window.navigator, "clipboard", {
      value: { writeText: async (text: string) => void copied.push(text) },
      configurable: true
    });
  });

  it("copies the value on screen after the full output loads, and after another pass is picked", async (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const block: WorkflowBlockRun = {
      ...looped,
      output: { text: "cut" },
      outputTruncated: true,
      passes: looped.passes!.map((pass) => ({ ...pass, output: { text: "first" } }))
    };
    render(undefined, block, "output");
    await click("text:");
    await click("Load full output");
    await click("Copy value");
    await click("#1");
    act(() => t.mock.timers.runAll());
    await click("Copy value");
    assert.deepEqual(copied, ["whole", "first"]);
  });
});
