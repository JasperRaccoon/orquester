import assert from "node:assert/strict";
import { afterEach, before, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { installDom, type } from "../../testing/dom";

// Loaded once the DOM globals exist: React DOM reads them when it loads.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let TodoView: typeof import("./TodoView").TodoView;
let useAppStore: typeof import("../../store/app").useAppStore;

let root: Root;

const dom = installDom({ pretendToBeVisual: true });

before(async () => {
  ({ act } = await import("react-dom/test-utils"));
  ({ createRoot } = await import("react-dom/client"));
  ({ TodoView } = await import("./TodoView"));
  ({ useAppStore } = await import("../../store/app"));
});

afterEach(async () => {
  await act(async () => root.unmount());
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
  await type(add, "にほん");

  for (const composing of [{ isComposing: true }, { keyCode: 229 }]) {
    await enter(mount.querySelector("textarea")!, composing);
    await enter(add, composing);
    assert.deepEqual(items(), ["日本"]);
  }
  await enter(add, {});
  assert.deepEqual(items(), ["日本", "にほん"]);
});

it("lists and adds to-dos on a plain-http page, where crypto.randomUUID is missing", async () => {
  Object.defineProperty(globalThis.crypto, "randomUUID", { value: undefined, configurable: true });
  try {
    useAppStore.setState({
      todos: [{ id: "t1", name: "List", body: "- [ ] a\n- [x] b" }] as never,
      saveTodoBody: async () => undefined
    });
    const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
    root = createRoot(mount);
    await act(async () => root.render(createElement(TodoView, { todoId: "t1", active: true })));
    const add = mount.querySelector<HTMLInputElement>('input[aria-label="Add a to-do"]')!;
    await type(add, "c");
    await act(async () => {
      add.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    });
    assert.deepEqual([...mount.querySelectorAll("textarea")].map((el) => el.value), ["a", "b", "c"]);
  } finally {
    delete (globalThis.crypto as { randomUUID?: unknown }).randomUUID;
  }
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
    await type(add, text);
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

it("a tab closed during a save and opened again goes on from the newest edit", async () => {
  const record = { id: "t2", scope: "project", refKey: "/w/p", name: "List", body: "- [ ] a", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
  const saves: Array<{ body: string; answer: () => Promise<void> }> = [];
  useAppStore.setState({
    todos: [record] as never,
    saveTodoBody: useAppStore.getInitialState().saveTodoBody,
    api: {
      updateTodo: (_id: string, { body }: { body: string }) =>
        new Promise((resolve) => {
          const updatedAt = `2026-01-01T00:00:0${saves.length + 1}.000Z`;
          saves.push({ body, answer: () => act(async () => resolve({ ...record, body, updatedAt })) });
        })
    } as never
  });
  const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
  const open = async () => {
    root = createRoot(mount);
    await act(async () => root.render(createElement(TodoView, { todoId: "t2", active: true })));
  };
  const close = () => act(async () => root.unmount());
  const items = () => [...mount.querySelectorAll("textarea")].map((el) => el.value);
  const addItem = async (text: string) => {
    const add = mount.querySelector<HTMLInputElement>('input[aria-label="Add a to-do"]')!;
    await type(add, text);
    await act(async () => {
      add.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    });
  };

  await open();
  await addItem("b");
  await close();
  await open();
  await addItem("c");
  await close();
  await open();
  assert.deepEqual(items(), ["a", "b", "c"]);
  await addItem("d");
  await close();
  assert.equal(saves.length, 1, "the saves stay one at a time");
  await saves[0]!.answer();
  assert.deepEqual(saves.map((save) => save.body), ["- [ ] a\n- [ ] b", "- [ ] a\n- [ ] b\n- [ ] c\n- [ ] d"]);
  await open();
  await saves[1]!.answer();
  assert.deepEqual(items(), ["a", "b", "c", "d"]);
});

it("an edit made just before a server switch goes to the server it was typed on", async () => {
  const record = { id: "t3", scope: "project", refKey: "/w/p", name: "List", body: "- [ ] a", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z" };
  const saves: string[] = [];
  const server = (name: string) =>
    ({ updateTodo: async (_id: string, { body }: { body: string }) => (saves.push(`${name}: ${body}`), { ...record, body }) }) as never;
  useAppStore.setState({
    todos: [record] as never,
    saveTodoBody: useAppStore.getInitialState().saveTodoBody,
    api: server("old"),
    activeConnectionId: "old"
  });
  const mount = dom.window.document.body.appendChild(dom.window.document.createElement("div"));
  root = createRoot(mount);
  await act(async () => root.render(createElement(TodoView, { todoId: "t3", active: true })));
  await type(mount.querySelector("textarea")!, "b");
  // The switch replaces the client first; the tab closes in the render it causes.
  await act(async () => {
    useAppStore.setState({ api: server("new"), activeConnectionId: "new", todos: [] });
    root.render(null);
  });
  assert.deepEqual(saves, ["old: - [ ] b"]);
});
