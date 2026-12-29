/**
 * The Runs mode, mounted: a gate that waits opens on the pass it waits on,
 * whatever pass of another step was on screen; a run that cannot be loaded
 * says why and is asked again.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import type { WorkflowBlockRun, WorkflowRun } from "@orquester/api";

import { edge, gate, loopEdge, node, T0, workflow } from "../../lib/workflows/testing";
import { buttonNamed, click as clickAndSettle, installDom, matchMediaStub } from "../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let WorkflowRunsMode: typeof import("./RunsMode").WorkflowRunsMode;
let PhoneLayoutContext: typeof import("./phone/phone-context").PhoneLayoutContext;
let OrquesterProvider: typeof import("../../context/orquester-context").OrquesterProvider;
let requestGateFocus: typeof import("../../lib/workflows/gate-focus").requestGateFocus;
let store: typeof import("../../lib/workflows/store");
let useAppStore: typeof import("../../store/app").useAppStore;

// React Flow draws a connection only between blocks it has measured; jsdom has no layout.
const dom = installDom({ pretendToBeVisual: true }, {
  matchMedia: matchMediaStub(),
  ResizeObserver: class {
    constructor(private readonly report: (entries: { target: Element; contentRect: { width: number; height: number } }[]) => void) {}
    observe(target: Element): void {
      this.report([{ target, contentRect: { width: 100, height: 100 } }]);
    }
    unobserve(): void {}
    disconnect(): void {}
  },
  DOMMatrixReadOnly: class {
    m22 = 1;
  }
});
for (const side of ["offsetWidth", "offsetHeight"]) Object.defineProperty(dom.window.HTMLElement.prototype, side, { value: 100 });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ WorkflowRunsMode } = await import("./RunsMode"));
  ({ PhoneLayoutContext } = await import("./phone/phone-context"));
  ({ OrquesterProvider } = await import("../../context/orquester-context"));
  ({ requestGateFocus } = await import("../../lib/workflows/gate-focus"));
  store = await import("../../lib/workflows/store");
  ({ useAppStore } = await import("../../store/app"));
});

let mount: HTMLDivElement;
let root: Root;

const EARLIER = "2026-09-28T09:00:00.000Z";

/** A block on its second pass; the first one ended. */
function twice(nodeId: string, type: "agent" | "gate", status: "succeeded" | "waiting"): WorkflowBlockRun {
  return {
    nodeId,
    name: nodeId,
    type,
    status,
    attempt: 1,
    pass: 2,
    startedAt: T0,
    ...(status === "succeeded" ? { endedAt: T0 } : {}),
    passes: [{ pass: 1, status: "succeeded", attempt: 1, startedAt: EARLIER, endedAt: EARLIER }]
  };
}

const run = {
  id: "r1",
  workflowId: "wf-1",
  workflowName: "Test",
  status: "running",
  trigger: { kind: "manual" },
  test: false,
  queuedAt: T0,
  startedAt: T0,
  pendingPersonGates: 1,
  definition: workflow(
    [node("t", "trigger.manual"), node("Review", "agent"), node("Gate", "gate")],
    [edge("t", "Review"), edge("Review", "Gate"), loopEdge("Gate", "Review", "choice:reject")]
  ),
  triggerPayload: null,
  blocks: { Review: twice("Review", "agent", "succeeded"), Gate: twice("Gate", "gate", "waiting") },
  takenEdges: [],
  deadEdges: [],
  gates: { g1: gate() }
} as unknown as WorkflowRun;

const api = {
  connection: { id: "local" },
  getWorkflowRun: async () => ({ run }),
  listWorkflowRuns: async () => ({ runs: [], before: null })
};

async function open(phone: boolean, client: unknown = api): Promise<void> {
  await act(async () => {
    root.render(
      createElement(OrquesterProvider, {
        runtime: "web" as never,
        api: client as never,
        useTitlebar: false,
        children: createElement(
          PhoneLayoutContext.Provider,
          { value: phone },
          createElement(WorkflowRunsMode, {
            workflowId: "wf-1",
            runId: "r1",
            selectRun: () => undefined,
            openEditor: () => undefined,
            show: true,
            summaryContext: {} as never
          })
        )
      })
    );
  });
}

function click(selector: string): void {
  const target = dom.window.document.querySelector(selector);
  assert.ok(target, selector);
  act(() => {
    target.dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }));
  });
}

/** The pass the details of the step on screen show. */
const passShown = (): string | null | undefined =>
  dom.window.document.querySelector('[role="group"][aria-label="Passes"] [aria-pressed="true"]')?.textContent;

beforeEach(async () => {
  store.resetWorkflows();
  mount = dom.window.document.createElement("div");
  dom.window.document.body.replaceChildren(mount);
  root = createRoot(mount);
  await store.loadWorkflowRun(api as never, "r1");
});

afterEach(() => {
  act(() => root.unmount());
  store.resetWorkflows();
});

describe("a waiting gate, asked for after an earlier pass of another step was opened", () => {
  it("Decide opens the pass that waits", async () => {
    await open(false);
    click('[aria-label="Review — passes"] button');
    assert.match(passShown() ?? "", /^#1/);
    const decide = buttonNamed("Decide", mount);
    assert.ok(decide);
    act(() => decide.click());
    assert.match(passShown() ?? "", /^#2/);
  });

  it("its notification leaves the earlier pass picked in the gate's own open details", async () => {
    await open(false);
    act(() => requestGateFocus({ runId: "r1", gateId: "g1" }));
    click('[role="group"][aria-label="Passes"] button');
    assert.match(passShown() ?? "", /^#1/);
    act(() => requestGateFocus({ runId: "r1", gateId: "g1" }));
    assert.match(passShown() ?? "", /^#2/);
  });

  it("on a phone, its notification opens the pass that waits", async () => {
    await open(true);
    click('[aria-label="Review — passes"] button');
    assert.match(passShown() ?? "", /^#1/);
    act(() => requestGateFocus({ runId: "r1", gateId: "g1" }));
    assert.match(passShown() ?? "", /^#2/);
  });
});

describe("a run that was picked and cannot be loaded", () => {
  before(() => useAppStore.setState({ connectionStatus: "connected" }));
  after(() => useAppStore.setState(useAppStore.getInitialState(), true));

  for (const phone of [false, true]) {
    it(`says why, and Try again loads it${phone ? " (phone)" : ""}`, async () => {
      store.resetWorkflows();
      const gone = Object.assign(new Error("HTTP 404"), { status: 404, code: "RUN_NOT_FOUND", serverMessage: "No workflow run with id r1." });
      let failing = true;
      const { definition: _definition, blocks: _blocks, gates: _gates, ...row } = run;
      await open(phone, {
        ...api,
        listWorkflowRuns: async () => ({ runs: [{ ...row, status: "succeeded" }], before: null }),
        getWorkflowRun: async () => {
          if (failing) throw gone;
          return { run };
        }
      });
      assert.match(mount.textContent ?? "", /No workflow run with id r1\./);
      failing = false;
      const again = buttonNamed("Try again", mount);
      assert.ok(again);
      await act(async () => again.click());
      assert.ok(mount.querySelector('ol[aria-label="Steps"]'));
    });
  }
});

describe("the run on the canvas", () => {
  it("a click on a connection keeps the pass picked in the block's details", async () => {
    await open(false);
    await clickAndSettle(buttonNamed("Canvas", mount));
    click('[role="group"][aria-label="Passes"] button');
    assert.match(passShown() ?? "", /^#1/);
    click(".react-flow__edge");
    assert.match(passShown() ?? "", /^#1/);
  });

  it("on a phone, a tap on a connection opens no sheet, and a tap on any block opens its own", async () => {
    await open(true);
    await clickAndSettle(buttonNamed("Canvas", mount));
    const sheet = () => dom.window.document.querySelector('[role="dialog"]')?.getAttribute("aria-label") ?? null;
    click(".react-flow__edge");
    assert.equal(sheet(), null);
    click('.react-flow__node[data-id="Gate"]');
    assert.match(sheet() ?? "", /^Gate/);
  });
});
