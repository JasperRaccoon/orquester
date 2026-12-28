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

it("keeps newer edits when an earlier save's event comes late", async () => {
  const record = { id: "t1", scope: "project", refKey: "/w/p", name: "List", body: "- [ ] a", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
  const saves: Array<{ body: string; answer: () => Promise<void> }> = [];
  const at = (second: number, body: string) => ({ ...record, body, updatedAt: `2026-01-01T00:00:0${second}.000Z` });
  useAppStore.setState({
    todos: [record] as never,
    saveTodoBody: useAppStore.getInitialState().saveTodoBody,
    api: {
      updateTodo: (_id: string, { body }: { body: string }) =>
        new Promise((resolve) => {
          const second = saves.length + 1;
          saves.push({ body, answer: () => act(async () => resolve(at(second, body))) });
        })
    } as never
  });
  const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
  root = createRoot(mount);
  const render = (active: boolean) => act(async () => root.render(createElement(TodoView, { todoId: "t1", active })));
  const items = () => [...mount.querySelectorAll("textarea")].map((el) => el.value);
  const event = (payload: unknown) =>
    act(async () => useAppStore.getState().applyEvent({ channel: "todos", type: "todo.updated", payload } as never));
  /** Adds an item; leaving the tab saves it at once. */
  const addItem = async (text: string) => {
    await render(true);
    const add = mount.querySelector<HTMLInputElement>('input[aria-label="Add a to-do"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(add, text);
      add.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    await act(async () => {
      add.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    });
    await render(false);
  };

  await addItem("b");
  await addItem("c");
  assert.deepEqual(saves.map((save) => save.body), ["- [ ] a\n- [ ] b"], "the second save waits for the first");
  await saves[0]!.answer();
  assert.equal(saves[1]?.body, "- [ ] a\n- [ ] b\n- [ ] c");
  await event(at(1, saves[0]!.body));
  assert.deepEqual(items(), ["a", "b", "c"], "while the second save is on its way");
  await saves[1]!.answer();
  await event(at(1, saves[0]!.body));
  assert.deepEqual(items(), ["a", "b", "c"], "after the second save's answer");

  await event(at(3, "- [ ] from another client"));
  assert.deepEqual(items(), ["from another client"]);
});
