import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import type { WorkflowRunSummary } from "@orquester/api";

import { ApiError } from "../../../lib/api-client";
import type { RunActionsState } from "./use-run-actions";
import { installDom } from "../../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let useRunActions: typeof import("./use-run-actions").useRunActions;

let root: Root;

const dom = installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ useRunActions } = await import("./use-run-actions"));
});

afterEach(() => act(() => root.unmount()));

it("an action's answer belongs to the run it was asked for", async () => {
  const fail = new Map<string, () => Promise<void>>();
  const api = {
    cancelWorkflowRun: (id: string) =>
      new Promise((_resolve, reject) => fail.set(id, () => act(async () => reject(new ApiError(409, "POST", `/api/workflow-runs/${id}/cancel`, undefined, { error: { code: "RUN_BUSY", message: `${id} would not stop` } })))))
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
