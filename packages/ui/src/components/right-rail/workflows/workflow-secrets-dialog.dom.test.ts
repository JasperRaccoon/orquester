/** The Workflow secrets dialog in a DOM: the scope it shows is the one its Delete acts on. */

import assert from "node:assert/strict";
import { after, before, describe, it, mock } from "node:test";
import { createElement } from "react";
import { JSDOM } from "jsdom";

import type { WorkflowSummary } from "@orquester/api";

let act: typeof import("react-dom/test-utils").act;
let createRoot: typeof import("react-dom/client").createRoot;
let WorkflowSecretsDialog: typeof import("./WorkflowSecretsDialog").WorkflowSecretsDialog;
let OrquesterProvider: typeof import("../../../context/orquester-context").OrquesterProvider;
let store: typeof import("../../../lib/workflows/store");
let useAppStore: typeof import("../../../store/app").useAppStore;

let dom: JSDOM;
const globals = ["window", "document", "HTMLElement", "Element", "Node", "navigator", "KeyboardEvent", "MouseEvent", "Event"] as const;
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
  ({ WorkflowSecretsDialog } = await import("./WorkflowSecretsDialog"));
  ({ OrquesterProvider } = await import("../../../context/orquester-context"));
  store = await import("../../../lib/workflows/store");
  ({ useAppStore } = await import("../../../store/app"));
});

after(() => {
  for (const name of globals) {
    const descriptor = saved.get(name);
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else delete (globalThis as Record<string, unknown>)[name];
  }
  delete (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
});

const workflow = (id: string): WorkflowSummary => ({
  id,
  name: id,
  enabled: true,
  revision: 1,
  project: { kind: "existing", projectPath: "/w/acme/app" },
  triggers: [],
  nodeCount: 1,
  errorCount: 0,
  activeRuns: [],
  createdAt: "",
  updatedAt: ""
});

describe("the Workflow secrets dialog", () => {
  it("opened before the workflows are known, One workflow lists and deletes that workflow's own secrets", async (t) => {
    // A closing modal hands focus back on a setTimeout; run it before the DOM goes.
    mock.timers.enable({ apis: ["setTimeout"] });
    const initial = useAppStore.getState();
    store.resetWorkflows();
    const deleted: [string, string | null | undefined][] = [];
    const secret = (name: string, scope: "global" | "workflow") => ({ name, scope, updatedAt: "" });
    const api = {
      connection: { id: "local" },
      listWorkflowSecrets: async (id?: string | null) => ({
        secrets: [secret("SHARED", "global"), ...(id ? [secret("OWN", "workflow")] : [])]
      }),
      deleteWorkflowSecret: async (name: string, id?: string | null) => void deleted.push([name, id])
    };
    useAppStore.setState({ connectionStatus: "connected", api: api as never });
    const mount = document.createElement("div");
    document.body.replaceChildren(mount);
    const root = createRoot(mount);
    t.after(() => {
      act(() => root.unmount());
      mock.timers.runAll();
      mock.timers.reset();
      store.resetWorkflows();
      useAppStore.setState(initial, true);
    });
    const flush = async () => {
      for (let i = 0; i < 4; i += 1) await act(async () => undefined);
    };
    const render = async (workflows: WorkflowSummary[]) => {
      await act(async () =>
        root.render(
          createElement(OrquesterProvider, {
            runtime: "web",
            api: api as never,
            useTitlebar: false,
            children: createElement(WorkflowSecretsDialog, { workflows, onClose: () => undefined })
          })
        )
      );
      await flush();
    };
    const click = async (find: (button: HTMLButtonElement) => boolean) => {
      const button = [...document.querySelectorAll("button")].find(find);
      assert.ok(button, "the button is there");
      await act(async () => button.click());
      await flush();
    };
    const names = () => [...document.querySelectorAll('section[aria-label$="secrets"] li')].map((row) => row.querySelector("[title]")?.getAttribute("title"));

    await render([]);
    assert.deepEqual(names(), ["SHARED"]);
    await render([workflow("wf-1")]);
    await click((button) => button.textContent === "One workflow");
    assert.deepEqual(names(), ["OWN"]);
    const askDelete = () => click((button) => /^Delete OWN/.test(button.getAttribute("aria-label") ?? button.textContent ?? ""));
    await askDelete();
    await render([workflow("wf-2")]);
    assert.deepEqual(names(), ["OWN"]);
    await askDelete(); // asks again: the first question was about another workflow's secret
    await click((button) => button.textContent === "Delete");
    assert.deepEqual(deleted, [["OWN", "wf-2"]]);
  });
});
