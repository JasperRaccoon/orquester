import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";

import { edge, loopEdge, node, workflow } from "../../../lib/workflows/testing";
import { installDom } from "../../../testing/dom";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let StepsView: typeof import("./StepsView").StepsView;

let root: Root;

const dom = installDom();

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ StepsView } = await import("./StepsView"));
});

afterEach(() => act(() => root.unmount()));

it("Enter and Space open a step from its card, and leave the buttons inside it to themselves", () => {
  const opened: string[] = [];
  const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
  root = createRoot(mount);
  const noop = () => undefined;
  act(() =>
    root.render(
      createElement(StepsView, {
        workflow: workflow(
          [node("t", "trigger.manual"), node("a", "shell"), node("if", "if")],
          [edge("t", "a"), edge("a", "if"), loopEdge("if", "a", "false")]
        ),
        problems: [],
        summaryContext: {},
        selectedNodeId: null,
        readOnly: false,
        onOpenStep: (id) => opened.push(id),
        onAddAfter: noop,
        onAddFirst: noop,
        onPickFirst: noop,
        onPickStarter: noop,
        onStepMenu: noop,
        onOpenLoop: noop
      })
    )
  );
  const card = mount.querySelector('[data-step-id="if"] [role="button"]')!;
  const press = (target: Element, key: string): boolean => {
    const event = new dom.window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
    act(() => void target.dispatchEvent(event));
    return event.defaultPrevented;
  };
  const buttons = [...card.querySelectorAll("button")];
  assert.ok(buttons.length >= 3, "the menu, an output's + and the loop");
  for (const key of ["Enter", " "]) {
    for (const button of buttons) assert.equal(press(button, key), false, "the browser clicks the button");
  }
  assert.deepEqual(opened, []);
  press(card, "Enter");
  press(card, " ");
  assert.deepEqual(opened, ["if", "if"]);
});
