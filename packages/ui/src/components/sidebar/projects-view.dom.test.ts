/**
 * What the sidebar's create dialogs do when the user moves on while a request
 * they wait for is still running.
 */

import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, describe, it, mock } from "node:test";
import { createElement } from "react";
import type { Root } from "react-dom/client";
import { JSDOM } from "jsdom";

import { OrquesterProvider } from "../../context/orquester-context";
import type { ApiClient } from "../../lib/api-client";
import { useAppStore } from "../../store/app";

// Loaded once the DOM globals exist: react-dom decides at load time which DOM events it can use.
let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let ProjectsView: typeof import("./ProjectsView").ProjectsView;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "HTMLInputElement", "HTMLTextAreaElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event", "localStorage"] as const;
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
  ({ ProjectsView } = await import("./ProjectsView"));
  // The view loads this on the first opening; loaded here, an opening shows at once.
  await import("./NewProjectModal");
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

describe("the sidebar's create dialogs", () => {
  let root: Root;
  const initial = { ...useAppStore.getState() };
  const api = { listProjects: async () => [] } as unknown as ApiClient;

  beforeEach(async () => {
    // A closed dialog hands focus back on a timer.
    mock.timers.enable({ apis: ["setTimeout"] });
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    root = createRoot(mount);
    useAppStore.setState({
      connectionStatus: "connected",
      workspaces: ["a", "b", "c"].map((name) => ({ name, path: `/w/${name}`, projectCount: 0 })),
      currentWorkspace: "b"
    } as never);
    await act(async () =>
      root.render(
        createElement(OrquesterProvider, { runtime: "web", api, useTitlebar: false, children: createElement(ProjectsView) })
      )
    );
  });

  afterEach(() => {
    act(() => root.unmount());
    mock.timers.runAll();
    mock.timers.reset();
    useAppStore.setState(initial, true);
  });

  const click = async (element: HTMLElement | undefined | null) => {
    assert.ok(element);
    await act(async () => element.click());
  };
  const menuItem = (label: string) =>
    [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent?.trim() === label);
  const dialog = (label: string) => document.querySelector<HTMLElement>(`[role="dialog"][aria-label="${label}"]`);

  /** Asks for a new project in "a", which loads until the returned function is called. */
  const newProjectInA = async () => {
    let loaded!: () => void;
    const load = new Promise<void>((resolve) => (loaded = resolve));
    const openWorkspace = async (name: string) => {
      useAppStore.setState({ currentWorkspace: name });
      if (name === "a") await load;
    };
    await act(async () => useAppStore.setState({ openWorkspace } as never));
    await click(document.querySelector<HTMLElement>('button[aria-label="Actions for a"]'));
    await click(menuItem("New project"));
    return () => act(async () => loaded());
  };

  it("opens New project once the workspace it was asked in has loaded", async () => {
    const finish = await newProjectInA();
    assert.equal(dialog("New project") === null, true);
    await finish();
    assert.ok(dialog("New project"));
  });

  it("drops a New project asked in a workspace the user left while it loaded", async () => {
    const finish = await newProjectInA();
    await click(document.querySelector<HTMLElement>('[data-workspace-row="c"] button'));
    await finish();
    assert.equal(useAppStore.getState().currentWorkspace, "c");
    assert.equal(dialog("New project") === null, true);
  });

  it("keeps New workspace open while it creates, so a failure is seen", async () => {
    let fail!: (error: Error) => void;
    const createWorkspace = () => new Promise<void>((_, reject) => (fail = reject));
    await act(async () => useAppStore.setState({ createWorkspace } as never));
    await click(document.querySelector<HTMLElement>('button[aria-label="New"]'));
    await click(menuItem("New workspace"));
    const input = document.querySelector<HTMLInputElement>("#new-workspace-name")!;
    const setter = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(input, "d");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(document.querySelector<HTMLElement>('button[type="submit"]'));

    await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    assert.ok(dialog("New workspace"), "Escape waits for the create");
    await act(async () => fail(new Error("offline")));
    assert.match(dialog("New workspace")!.querySelector('[role="alert"]')?.textContent ?? "", /Could not create the workspace/);

    await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    assert.equal(document.querySelector("#new-workspace-name") === null, true, "then it closes");
  });
});
