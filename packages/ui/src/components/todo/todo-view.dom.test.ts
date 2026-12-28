import assert from "node:assert/strict";
import { after, afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let TodoView: typeof import("./TodoView").TodoView;
let useAppStore: typeof import("../../store/app").useAppStore;

let dom: JSDOM;
let root: Root;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "Event"] as const;
const saved = new Map<string, PropertyDescriptor | undefined>();

before(async () => {
  dom = new JSDOM("<!doctype html><body></body>", { url: "http://localhost/", pretendToBeVisual: true });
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
  ({ TodoView } = await import("./TodoView"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root.unmount());
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

it("leaves the Enter that confirms an input-method candidate to the input method", async () => {
  useAppStore.setState({
    todos: [{ id: "t1", name: "List", body: "- [ ] 日本" }] as never,
    saveTodoBody: async () => undefined
  });
  const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
  root = createRoot(mount);
  await act(async () => root.render(createElement(TodoView, { todoId: "t1", active: true })));

  const items = () => [...mount.querySelectorAll("textarea")].map((el) => el.value);
  const add = mount.querySelector<HTMLInputElement>('input[aria-label="Add a to-do"]')!;
  const enter = (target: Element, init: KeyboardEventInit) =>
    act(async () => {
      target.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...init }));
    });
  await act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(add, "にほん");
    add.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });

  for (const composing of [{ isComposing: true }, { keyCode: 229 }]) {
    await enter(mount.querySelector("textarea")!, composing);
    await enter(add, composing);
    assert.deepEqual(items(), ["日本"]);
  }
  await enter(add, {});
  assert.deepEqual(items(), ["日本", "にほん"]);
});
