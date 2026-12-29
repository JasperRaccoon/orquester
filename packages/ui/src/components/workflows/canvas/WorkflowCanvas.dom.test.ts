/** The canvas, mounted with React Flow: what a click leaves selected, and the size a note is drawn at. */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import type { Workflow } from "@orquester/api";

import type { EditorSelection } from "../../../lib/workflows/editor-store";
import { edge, node, workflow } from "../../../lib/workflows/testing";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let StandaloneWorkflowCanvas: typeof import("./WorkflowCanvas").StandaloneWorkflowCanvas;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event", "SVGElement", "requestAnimationFrame", "cancelAnimationFrame", "ResizeObserver", "DOMMatrixReadOnly"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
  // React Flow measures with these; jsdom has no layout.
  Object.assign(dom.window, {
    ResizeObserver: class {
      observe(): void {}
      unobserve(): void {}
      disconnect(): void {}
    },
    DOMMatrixReadOnly: class {
      m22 = 1;
    }
  });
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
  ({ StandaloneWorkflowCanvas } = await import("./WorkflowCanvas"));
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

let mount: HTMLDivElement;
let root: Root;
let selection: EditorSelection;
let shown: Workflow;

function render(): void {
  root.render(
    createElement(StandaloneWorkflowCanvas, {
      workflow: shown,
      selection,
      onChange: (recipe) => {
        shown = recipe(shown);
        render();
      },
      onSelectionChange: (next) => {
        selection = next;
        render();
      }
    })
  );
}

beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout"] });
  mount = dom.window.document.createElement("div");
  dom.window.document.body.replaceChildren(mount);
  root = createRoot(mount);
});

afterEach(() => {
  act(() => root.unmount());
  mock.timers.reset();
});

describe("selecting on the canvas", () => {
  it("a click on a block while a connection is selected selects the block and lets go of the connection", () => {
    shown = workflow([node("t", "trigger.manual"), node("a", "agent")], [edge("t", "a", "success", "e1")]);
    selection = { nodeIds: [], edgeIds: ["e1"] };
    act(render);
    act(() => {
      mount
        .querySelector('.react-flow__node[data-id="a"]')!
        .dispatchEvent(new dom.window.MouseEvent("click", { bubbles: true, cancelable: true }));
    });
    assert.deepEqual(selection, { nodeIds: ["a"], edgeIds: [] });
  });
});

describe("resizing a note", () => {
  it("the note follows the drag, and an undo gives it its old size back", () => {
    const original = workflow([node("n", "note", { text: "Hi", color: "yellow" })], []);
    shown = original;
    selection = { nodeIds: ["n"], edgeIds: [] };
    act(render);
    const box = (): string => {
      const { width, height } = mount.querySelector<HTMLElement>('.react-flow__node[data-id="n"]')!.style;
      return `${width} ${height}`;
    };
    const mouse = (target: EventTarget, type: string, at: number): void =>
      act(() => {
        target.dispatchEvent(new dom.window.MouseEvent(type, { bubbles: true, cancelable: true, view: dom.window as never, clientX: at, clientY: at }));
      });
    const handle = mount.querySelector(".react-flow__resize-control.handle.bottom.right")!;
    assert.equal(box(), "240px 160px");
    mouse(handle, "mousedown", 0);
    mouse(dom.window, "mousemove", 200);
    const dragged = box();
    assert.notEqual(dragged, "240px 160px");
    mouse(dom.window, "mouseup", 200);
    assert.equal(box(), dragged);
    shown = original;
    act(render);
    assert.equal(box(), "240px 160px");
  });
});
