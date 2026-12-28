/** The workspace tree in a DOM: an action the daemon refuses says so. */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { OrquesterProvider } from "../../context/orquester-context";
import { ApiError, type ApiClient } from "../../lib/api-client";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let WorkspaceList: typeof import("./WorkspaceList").WorkspaceList;
let useAppStore: typeof import("../../store/app").useAppStore;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "HTMLInputElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event", "localStorage"] as const;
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
  ({ WorkspaceList } = await import("./WorkspaceList"));
  ({ useAppStore } = await import("../../store/app"));
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

describe("the workspace tree", () => {
  let root: Root;
  let initial: ReturnType<typeof useAppStore.getState>;

  const refuse = (message: string) => async () => {
    throw new ApiError(409, "POST", "/api/x", undefined, { message });
  };
  const api = {
    createProject: refuse("A project called web exists."),
    updateProject: refuse("The project is busy."),
    deleteProject: refuse("The folder is in use."),
    updateWorkspace: refuse("The workspace is busy."),
    deleteWorkspace: refuse("A project is in use."),
    createTodo: refuse("Too many lists."),
    deleteTodo: refuse("The list is gone.")
  } as unknown as ApiClient;

  const render = async (inlineCreate: "folder" | "todo" | null = null) => {
    await act(async () =>
      root.render(
        createElement(OrquesterProvider, {
          runtime: "web",
          api,
          useTitlebar: false,
          children: createElement(WorkspaceList, {
            inlineCreate,
            onInlineCreateDone: () => undefined,
            onCreate: () => undefined,
            onNewWorkspace: () => undefined
          })
        })
      )
    );
  };

  beforeEach(() => {
    initial = useAppStore.getState();
    useAppStore.setState({
      api,
      notice: null,
      connectionStatus: "connected",
      currentWorkspace: "ws",
      workspaces: [{ name: "ws", path: "/w/ws", projectCount: 1 }],
      projects: [{ name: "app", workspace: "ws", path: "/w/ws/app" }],
      todos: [{ id: "t1", scope: "workspace", refKey: "ws", name: "chores", body: "", createdAt: "", updatedAt: "" }]
    });
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    root = createRoot(mount);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    useAppStore.setState(initial, true);
  });

  const click = async (element: HTMLElement | undefined | null, what: string) => {
    assert.ok(element, what);
    await act(async () => element.click());
  };
  const menu = async (row: string, item: string) => {
    await click(document.querySelector<HTMLElement>(`button[aria-label="Actions for ${row}"]`), row);
    await click([...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((el) => el.textContent?.trim() === item), item);
  };
  const type = async (input: HTMLInputElement | null, value: string) => {
    assert.ok(input);
    const setter = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };
  const confirmDelete = () =>
    click([...document.querySelectorAll<HTMLElement>('[role="dialog"] button, [role="alertdialog"] button')].find((b) => b.textContent?.trim() === "Delete"), "the dialog's Delete");
  const submitName = async (value: string) => {
    const input = document.querySelector<HTMLInputElement>('input[placeholder$="-name"]');
    await type(input, value);
    await act(async () => input!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })));
  };

  it("shows the daemon's reason when it refuses to create, archive or delete", async () => {
    const actions: Array<[title: string, message: string, run: () => Promise<void>]> = [
      ["Could not archive app", "The project is busy.", () => menu("app", "Archive")],
      ["Could not delete app", "The folder is in use.", () => menu("app", "Delete").then(confirmDelete)],
      ["Could not delete chores", "The list is gone.", () => menu("chores", "Delete").then(confirmDelete)],
      ["Could not archive ws", "The workspace is busy.", () => menu("ws", "Archive")],
      [
        "Could not delete ws",
        "A project is in use.",
        async () => {
          await menu("ws", "Delete");
          await type(document.querySelector<HTMLInputElement>('[role="dialog"] input, [role="alertdialog"] input'), "ws");
          await confirmDelete();
        }
      ],
      ["Could not create web", "A project called web exists.", () => render("folder").then(() => submitName("web"))],
      ["Could not create ideas", "Too many lists.", () => render("todo").then(() => submitName("ideas"))]
    ];
    await render();
    for (const [title, message, run] of actions) {
      useAppStore.setState({ notice: null });
      await run();
      assert.partialDeepStrictEqual(useAppStore.getState().notice, { title, message });
    }
  });
});
