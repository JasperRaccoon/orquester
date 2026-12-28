import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import type { WorkflowRunSummary } from "@orquester/api";

import type { RunActionsState } from "./use-run-actions";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let useRunActions: typeof import("./use-run-actions").useRunActions;

let dom: JSDOM;
let root: Root;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "Event"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/" });
  for (const name of globals) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, {
      value: (dom.window as unknown as Record<string, unknown>)[name],
      configurable: true,
      writable: true
    });
  }
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ useRunActions } = await import("./use-run-actions"));
});

afterEach(() => act(() => root.unmount()));

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

it("an action's answer belongs to the run it was asked for", async () => {
  const fail = new Map<string, () => Promise<void>>();
  const api = {
    cancelWorkflowRun: (id: string) =>
      new Promise((_resolve, reject) => fail.set(id, () => act(async () => reject(new Error(`${id} would not stop`)))))
  } as never;
  let actions!: RunActionsState;
  const Probe = ({ id }: { id: string }) => {
    actions = useRunActions(api, { id, workflowId: "wf-1" } as WorkflowRunSummary, null);
    return null;
  };
  root = createRoot(dom.window.document.body.appendChild(dom.window.document.createElement("div")));
  const select = (id: string) => act(() => root.render(createElement(Probe, { id })));

  select("a");
  act(() => actions.cancel());
  select("b");
  assert.equal(actions.busy, null);
  act(() => actions.cancel());
  await fail.get("a")!();
  assert.deepEqual([actions.busy, actions.error], ["cancel", null]);

  select("a");
  assert.deepEqual([actions.busy, actions.error], [null, "a would not stop"]);
});
